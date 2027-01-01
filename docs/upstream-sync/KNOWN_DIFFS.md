# Known CodeGraph Equivalence Differences

This file is parsed by `codegraph-bench::oracle::diff::KnownDiffs` for Tier-3
differences only. Tier-1 and Tier-2 differences are never allowlisted by this
file.

## Rule format

One grep-able rule per line:

```text
RULE tier=3 surface=<surface> key=<substring-or-*> justification=<short-token>
```

- `tier`: currently only `3` can allow a diff.
- `surface`: presentation or behavioral surface name reported by the differ.
- `key`: substring matched against the diff key, or `*` for the whole surface.
- `justification`: short no-spaces reason; expand with prose nearby when needed.

## Current rules

No Tier-3 rules are active yet.

## Canonicalized by design, not allowlisted

Timestamps are stripped before comparison and are therefore not represented as
Tier-3 rules:

- `nodes.updated_at`
- `files.modified_at`
- `files.indexed_at`

## Deferred colby resolution behavior (Task 20, codegraph-resolve)

The v1 Rust port of `reference/colby/src/resolution/` ships the two CORE
deterministic strategies — import resolution (`import-resolver.ts`) and name
matching (`name-matcher.ts`) — orchestrated by `ReferenceResolver`
(`index.ts`), plus concrete `FrameworkResolver` implementations behind the
`FrameworkResolver` trait EXTENSION POINT (`crates/codegraph-resolve/src/framework.rs`):
Laravel, Drupal, Express, NestJS, React, Vue, Godot, Tauri, Nuxt, React Router, TanStack Router,
Next.js, Svelte, SvelteKit, Vue Router, Angular Router, Astro, Django, Flask,
FastAPI, Rails, Spring, Play, the React Native bridge, Expo modules (their JavaScript side and their Swift and Kotlin declarations), Expo Router, Go, GoFrame, Rust (axum and actix), ASP.NET, SwiftUI, UIKit, Vapor, the Swift–Objective-C bridge and Fabric's view components and Terraform (`crates/codegraph-resolve/src/frameworks/`), detected per-project by
`detect_frameworks`. The other colby resolvers stay deferred. The following
colby behaviors are intentionally NOT ported in v1:

- **The other framework-specific resolvers** — every concrete `FrameworkResolver`
  in `reference/colby/src/resolution/frameworks/**` EXCEPT those above:
  CICS's, which is left out with COBOL (OD-2). These
  are an additive heuristic layer; on a project where none
  of them is detected the orchestrator holds an empty resolver list, so
  behavior matches colby with zero frameworks detected. Astro's extraction
  (frontmatter + `<script>` delegation, template `{call(...)}` and
  `<Component>` refs) is the embedded extractor's
  (`crates/codegraph-extract/src/embedded/astro.rs`, #768), and its framework
  resolution (`astro:*` module imports, the `Astro` global, `src/pages` routes,
  components named in markup) the Astro resolver's (`frameworks/astro.rs`).
  Re-enable any of the deferred resolvers by adding it to `frameworks/` and the
  `detect_frameworks` registry — no orchestrator change required.
- **Django's ORM dispatch (W7-19b)** — colby's Django resolver links
  `_iterable_class` to `ModelIterable.__iter__` (0.7), written for Django's own
  source. Its answer reads the class named `ModelIterable` while its edge's
  target is `__iter__`, so a second `ModelIterable`, or that class gaining an
  `__iter__`, changes the answer where a sync finds the edge by neither the
  target's name nor the reference's. It waits for a sync lane that reads it;
  Django claims no `_iterable_class` (`frameworks/python.rs`).
- **FastAPI mounts through an absolute import (W7-19b)** — a router mounted
  through an absolute import (`from app.api.routes import items`, then
  `api_router.include_router(items.router)`) keeps its routes' file names:
  the port finds the mounted module as colby's `b635dd46` does, by an import
  path that reads no Python package root, and `app.api.routes.items` names no
  file that way. A relative import's module is followed. colby resolves the
  absolute import from the project's package roots since #1921 (`6fe9dc12`),
  which would name fastapi-realworld's routes `POST /users/login` and the
  like; that is row 70 of the 2026-10-22 audit, a PORT row left to the next
  round (`frameworks/python.rs`).
- **Python calls through a class name (#1935)** — colby's `e043efbc` binds
  a Python call through a class name, `Logger.log()`, or through a receiver
  named after a class, `logger.log()`, to that class itself: its own method,
  else the nearest one a declared supertype has, a factory base's class
  included; a class declared inside a function is named only there; and
  production code never names a test suite's class. Here both strategies
  take the first method of the class's file whose qualified name contains
  the class's name, and a receiver named after a class walks no supertype
  (`find_method_in_class`, `name_matcher.rs`): `Logger.log()` and
  `logger.log()` take `FileLogger::log`, `Form.is_valid()` on
  `Form(BaseForm)` takes `AdminForm::is_valid`, `manager.get_queryset()` on
  `Manager(BaseManager.from_queryset(QuerySet))` takes
  `CurrentSiteManager::get_queryset` and `manager.filter()` reaches nothing,
  and `File.write(…)` reaches the `File` a test method declares in its body.
  The factory base itself is read for the class-name walk, module instances
  and method values ("Python base lists" under KEEP-RUST). This is the
  Python half of row 71 of the 2026-10-22 audit, left to the next round;
  `pr1935_python_owner_class_cases_pin_the_unported_class_name_strategy`
  (`crates/codegraph-cli/tests/probes/py_bases.rs`) pins today's edges.
- **A Python package's star import before a submodule (#1921)** — colby's
  `pythonPackageBinds` asks `findExportedSymbol`, whose wildcard branch
  reads a star import in the package's `__init__.py` (`from .core import
  *`) through `pythonStarAllows`: it binds the names `core.__all__` lists,
  else every name not starting with `_`, as `from m import *` does, so
  `from pkg import helpers` beside `pkg/helpers.py` takes what the star
  binds, as CPython's `_handle_fromlist` reads the package's attribute
  first. Here a star import of the package binds no name before a
  submodule, and the submodule answers, as it did before #1921's port; the
  package's own definitions and its named re-exports still bind first
  (`python_package_binds`, `import_resolver.rs`). With no submodule of the
  name, the generic import loop still follows the star to any name its
  source holds, one `__all__` leaves out included, where colby applies
  `pythonStarAllows` there too and leaves that name unresolved. Left to a
  later round with the sync lanes a star binding needs;
  `pr1921_a_package_star_import_binds_no_name_before_its_submodule` and
  `a_package_star_import_still_reexports_through_the_import_loop`
  (`crates/codegraph-cli/tests/probes/py_modules.rs`) pin today's edges.
- **`candidates` on framework references** — colby's Astro endpoint and
  Next.js route-handler references carry `candidates: [method]`, which no
  resolution step reads. A framework reference here carries none (`RefView`
  has no such field), so an unresolved one's `unresolved_refs.candidates` is
  `NULL` where colby's holds the list.
- **Dynamic-dispatch synthesis passes** — of `SYNTH_PASSES`
  (`callback-synthesizer.ts`), the field, closure-collection, emitter,
  render, JSX, Pascal form, Flutter, C++ override, interface override, Kotlin
  expect/actual, gRPC stub, MyBatis, gin middleware-chain, redux-thunk,
  object-registry, RTK Query, Pinia, Vuex, Celery, Spring event, MediatR,
  Sidekiq, Laravel event, C function-pointer, GoFrame route and Go func-field
  passes, the cross-tier and test-request passes (`tier-synthesizer.ts`), the
  React Native event-channel, Fabric native-view, Expo cross-platform and
  React Native cross-platform passes, the Vue and Angular template passes,
  the SvelteKit loader and page passes, the ArkUI state, emitter and route
  passes, the Erlang behaviour pass, the Nix option-path pass, the Expo
  Router return pass and the Next.js, React Router, TanStack Router, Vue
  Router and SvelteKit link passes, and the Go prerequisites
  (`go-method-contains`, `go-implements`) are ported
  (`crates/codegraph-resolve/src/synthesis/`); the others draw no edge here
  yet. colby reads no Expo Router `<Link href>`, `<Redirect href>` or
  `Stack.Screen` name either (`frameworks/expo-router.ts`, "Not covered
  yet"). Two colby readings are
  ported as they behave: a Next.js `href={{ pathname }}` names nothing, as
  colby's sticky key, started at an offset of the whole source in a slice
  that starts there, never matches; and an Expo helper is the one function
  of its name in the navigation's file, else the project's, colby's step
  between them reading an import mapping's `resolvedPath`, which nothing
  sets. The C++ override pass is `b635dd46`'s: #2609's skip of
  a member template's explicit specialization, which shares the template's
  name, is a PORT row of the same audit, left with its extraction half. An
  ArkTS interface's method signature is no node here (the ArkTS spec's
  missing `method_signature`), so a call through it reaches no
  implementation, and an ArkTS interface's `extends` clause yields no
  supertype: #2726 reads the clause here for TypeScript and TSX only, where
  upstream reads it in every grammar that has it, the ArkTS one included.
  An ArkTS typed call takes neither #2726's method from its type's own
  supertypes nor its walk by name along classes only, both of which
  upstream applies to ArkTS: an ArkTS `struct` component would lose the walk
  by name it has today.
- **Razor `@using` cascade resolution** — `resolveRazorUsing` / `getRazorUsings`
  (`index.ts:1116-1158`), tied to the Razor framework layer.

None of the above are Tier-3 allowlist rules: they do not introduce a different
value for a surface colby produces on the validated mini golden — they are
additional resolution paths colby would exercise only on inputs outside the v1
core scope. They are recorded here per Task 20's requirement to document deferred
colby resolution behavior.

## #2c — callback function_ref (colby 8a114ba5 / #756, multi-language)

The Rust port captures colby's "function-as-value / callback registration"
feature (`reference/colby/src/extraction/function-ref.ts`) and resolves it as a
`references` edge tagged `fnRef: true` / `resolvedBy: "function-ref"`. The model
is internal-only: extraction emits an `UnresolvedRef` with `is_function_ref`,
persisted via the literal `unresolved_refs.reference_kind` string `function_ref`
(no `.schema` change — the column has no CHECK constraint), read back as
`references` + `is_function_ref`, and resolved to a `references` edge.

Upstream #1820 extends that same model to statically receiver-qualified method
values in TypeScript/JavaScript and Python. `obj.method` and proven
`this.field.method` callbacks reuse the ordinary conservative method target
selection, but the persisted edge remains `References` with `fnRef:true`; no
immediate `Calls` edge is fabricated. Call-result, index, literal, missing-type,
and ambiguous receiver shapes remain unresolved.

15 of the 17 supported languages produce edge sets BYTE-IDENTICAL to colby 1.0.1
for the function_ref feature (TS/JS/TSX/JSX, Python, Go, Rust, C, C++, Java,
Kotlin, Ruby, PHP, C#, Swift, Scala, Lua/Luau). Dart carries a minor,
pre-existing grammar-modeling divergence ORTHOGONAL to function_ref:

- **Dart** — colby's Dart extractor sets `functionTypes: ['function_signature']`,
  so its generic walker descends into a `function_declaration`'s body at FILE
  scope and emits an extra duplicate `file -> fn` fnRef edge alongside the
  enclosing-function edge. The Rust port models a Dart function as the whole
  `function_declaration` (consuming its body once), so it emits only the
  enclosing-function fnRef edge. This is a function-node-modeling difference that
  predates function_ref; forcing the duplicate would require remodeling Dart
  function extraction (regression risk on existing Dart goldens).

Pascal differed here until a routine's body was walked under the routine (G19
of the 2026-10-22 audit; rows 3 and 8 of
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md)): in
`tree-sitter-pascal` a `defProc` nests the `declProc` header and the `block`
body as siblings, and the walker now reads that `block` under the routine's
node, so a `@Handler` callback inside a procedure body is attributed to the
procedure, as colby attributes it.

It is not a Tier-3 allowlist rule on the validated mini golden (mini is
TS/Python with no callbacks); it is recorded here as a scoped follow-up.

## Task 22 — MCP tool output (Tier-2 text-formatting differences)

The Task 22 parity corpus compares the 8 upstream tools; the Rust server also
exposes the additive `codegraph_check` and `codegraph_export` tools. Those 8
shared tools render byte-identically on the mini golden EXCEPT the following
text-formatting / relevance-ordering differences. Six of the eight shared tools (`codegraph_search`, `codegraph_callers`,
`codegraph_callees`, `codegraph_impact`, `codegraph_node` symbol+file modes,
`codegraph_files` tree/flat/grouped) are byte-identical; the diffs below are
confined to `codegraph_explore` and `codegraph_status`, apart from the
`files` entries below (`codegraph_files` and CLI `files --json`) in cases the
mini golden does not hold.

- **`codegraph_explore` follows colby's gather, ranking, Flow spine and
  skeletons, with these differences of mechanism.** The port gathers the
  subgraph as `findRelevantContext` walks it (the type hierarchy, a three-hop
  breadth-first walk from each entry point with the per-file and
  non-production caps, the edges among what was kept), adds `handleExplore`'s
  glue and named-symbol seeds, and ranks the files as `handleExplore` does
  (kind-weighted scores, the generated, ambient and low-value damping, the
  relative floor, Random-Walk-with-Restart graph relevance, the relevance
  gate, the #1064 buried-type rescue and the comparator with its multi-term
  corroboration tier). It opens with the same Flow section, follows it with
  the "Dynamic-dispatch links among your symbols" section as `e8ddc4e2`
  prints it (#2748, #2751), weighs the Flow's spine in clusters and windows,
  and collapses off-spine polymorphic siblings to signatures
  (`adaptiveExplore`). The `Found` line counts the files whose
  source the response shows and their listed symbols (#1046), as colby's does.
  - The entry points are the Rust search's eight best matches of colby's
    high-value kinds; colby's multi-channel search in `findRelevantContext`
    (its camelCase and compound-term channels, the low-confidence note) is not
    ported.
  - A long query is cut to 128 terms and 64 of symbol names, code-shaped
    words first, as colby cuts it (#2804), but for the one Rust search: the
    terms are those the full-text search splits the query's distinct words
    into (`Engine::ServeHTTP` is two, and a pasted JSON blob keeps its first
    ones as one word), where colby's are the parts, compounds and stems
    `extractSearchTerms` gives, and the words either list keeps are searched
    together, once each, in the order they come. A symbol name there is
    ASCII-shaped, so a Han, kana or Hangul word counts only as a term, where
    colby counts it among the symbols since `c12a7b6a` (#3031); this is left
    for the next round.
  - Explore's search leaves out three kinds of full-text term a syntax
    character cut off a longer word: a term of one letter or digit (the `s` of
    `what's`, the `1,` of `retry:1,`), a term of digits alone (the `10.0,` and
    `3}` of `{"x":10.0,"retry":3}`) and the end of a contraction right after a
    `'` (`s`, `t`, `d`, `m`, `ve`, `re` or `ll` in any case: the `ve` of
    `should've`). The index reads every term as a prefix, and a number such as
    `10.0,` as the phrase `10 0*`, so such a term costs a read of every
    indexed word that starts with its last part, and a pasted list of points
    is little else. colby's explore never searches terms under three
    characters (`extractSearchTerms` drops them). Every other term is searched
    whole (`Point.x`, `i18n.t`, `x86_64`), a word that is one term (`a`,
    `(x)`, `42`, `10.0,`) keeps it, a word holding a `"` loses such terms as
    any other does, and a query that holds nothing but such terms (`f(x)`,
    `{"a":"1"}`, a pasted list of points alone) is searched as typed, so it
    can still give the search up to 128 such prefixes. Beside a word that
    keeps something to search, a word of nothing but such terms and the
    characters around them (`12:5`, `127.0.0.1:8080`, `x:1`, `I'd`, `f(1)`)
    goes whole, so `createSourceFile 12:5` is searched and ranked as
    `createSourceFile`, not as `createSourceFile` and a word `:`. Search and
    `codegraph_search` keep every term, as colby's `searchNodes` does, and pay
    for them now that `(`, `)`, `'`, `"` and `:` separate words (#3069). The
    full-text index also holds each node's id (`{kind}:{hex}`, or
    `file:{path}` for a file), so a one-character prefix matches ids too: on
    typescript-large `"f"*` matches the ids of 114,134 of its 358,640 nodes
    (every `function:` and `file:` id, and every id whose hex starts with `f`)
    and `"1"*` 20,274. Measured on typescript-large at 7964e22f, fast-release builds of
    55b18e4f (before the port) and fdaf3e82's code (the search path is
    unchanged since), 5 interleaved runs each, p50 [min-max], a shared 32-core
    Linux host, 2026-12-10 (load 3-6): searches holding contractions took
    1.34-1.48x as long, the slowest
    `search "WHY DOESN'T createProgram WORK? IT'S BROKEN"` 0.66 s [0.65-0.68]
    and 0.97 s [0.93-1.01]; searches holding a term of one letter or digit
    that `(`, `)`, `:` or `"` cut off took 1.17-1.63x as long, the slowest
    `search "f(0) f(1) f(2) createSourceFile"` 0.79 s [0.79-0.80] and 1.29 s
    [1.27-1.36], then `search "createSourceFile lang:c++"` 1.62x, whose
    `lang:` value names no language and is searched as words. The same
    question without apostrophes and `search createSourceFile` took the same
    time (0.98x, 1.00x). The extra prefixes also move results:
    `search "I've seen getTypeOfSymbol fail when it's called twice"` no longer
    lists src/compiler/types.ts's `getTypeOfSymbol` among its first 10 (third
    before). Explore and `codegraph context` pay the same way for a query of
    such terms alone, which they search as typed (`explore "f(x)"` 0.54 s
    [0.53-0.57] and 0.85 s [0.83-0.87], 1.58x; `explore '{"a":"1"}'` 1.53x),
    and for a `kind:` value that names no kind, which is text searched as two
    words (`explore "createSourceFile kind:func"` 0.87 s [0.86-0.91] and
    0.99 s [0.97-1.00], 1.13x; `context` the same query 1.13x). The query is
    parsed once, as typed: the `kind:`, `lang:`, `path:` and `name:` filter
    words are outside this rule and the 128 and 64 bounds, and no word of the
    bounded text is read as a filter. A `kind:` filter does not narrow
    explore's or `codegraph context`'s entry points, which keep their
    high-value kinds and gain the kind it names; search narrows by it.
  - colby's CG-12 score-proportional allocation is not ported: a file's budget
    is the per-file ceiling (`1.5 × maxCharsPerFile`), the skeleton view's
    allowance is that ceiling, and a spine file the ceiling clipped renders
    again into the unspent budget (#2068) where colby funds it first. CG-17/18
    cross-call dedup and CG-21 carry are not ported either.
  - Where colby's order falls to Map insertion order, the port decides by path
    or id: tied candidate files, named-symbol candidates (generated files last,
    where colby reads SQLite row order), skeleton symbols by start line, column
    and id, and the random walk over the nodes sorted by id.
  - The Flow builder's own dynamic-boundary and polymorphic-dispatch
    announcements are not ported; the port's boundary scan over the explore
    seeds runs instead.
  - The low-value files (the hard filter drops them, and a link into one
    through an end the query did not name goes last) are colby's #2557
    reading, ported: the engine's wide test predicate, a singular
    `__test__/`, and `icon`, `icons` and `i18n` as whole words. The narrow
    half of that predicate (`is_test_path`) reads colby's unit-test folders
    (#2484) as `isTestPath` does: a `unittests/` folder (LLVM's, Breakpad's)
    and one named `<name>_unittest/`, `<name>-unittest/`, `<name>_unittests/`
    or `<name>-unittests/` (glog's `dcheck_unittest/`). A bare `unittest/` is
    no test folder to either.
  - The blast radius's Rust test reading (#3265, #3343) parses a caller's
    file, and the parent module files that declare it, only when the file is
    inside the project, matches the index and is at most 256 KiB. colby too
    reads no file a link takes outside the project, but it reads the current
    disk at any size, so for a file edited since the last sync or one above
    256 KiB, colby can count a `#[cfg(test)]` caller as a test where the port
    judges it by path and qualified name alone.
  - The port reads a module and its `cfg` from the syntax tree, where colby
    reads lines. The port finds a module declared or written on its
    attribute's line (`#[cfg(test)] mod tests;`, `#[cfg(test)] mod t {`),
    which colby misses; colby then carries the `cfg` on to the next line, so
    the module or item there counts as a test to colby and not to the port.
    colby's inline pattern also misses a raw-identifier module
    (`mod r#async {`) under `#[cfg(test)]`, which the syntax tree gives the
    port like any other. It matches a `cfg` with its whitespace removed, so
    `#[cfg( test )]`, `#[cfg(all( test, unix))]` and a `cfg(all(…))` spread
    over several lines are test `cfg`s to the port and none to colby. It
    skips a declaration that carries `#[path = "…"]`: for `#[cfg(test)]`,
    `#[path = "other.rs"]` and `mod tests;` on three lines, the port counts
    no file as a test, while colby counts the `tests.rs` beside the parent;
    neither follows the path to `other.rs`. It reads only item lists, the
    file's and each inline module's, so a `#[cfg(test)] mod` inside a
    function body is not read, where colby's line scan finds it.
  - #2655's ranking rules (`tools.ts` v1.6.4 4995-5009 and 5292-5296) are
    ported: a `references` edge between two type declarations connects
    neither end to an entry point, and the graph relevance walk leaves out a
    C, C++ or Objective-C type declaration's `references` edges. Its third
    site, which skips such an edge when colby opens a source window at an
    edge's line (6909-6913), is N/A: the port clusters a file's source by its
    symbols' line ranges and opens no window at an edge's line. Such edges
    come today from a Go alias or defined type, a TypeScript or Swift type
    alias, a Swift class or struct to its properties' types, a Dart class or
    enum to its fields' types and a Dart extension to its `on` type; the
    C-family edges come with the extractor change
    that adds them.
  - Left for the next round: #2789, the dominant file's directory boost
    (#2575, #2785), and the search terms of `c12a7b6a` (#3031): the port's
    `extract_search_terms`, which scores a result's path against the query,
    keeps its #1372 rule for non-ASCII words, with no ASCII view, no cut where
    Han, kana or Hangul meets another script, and two characters enough in any
    script. `getTopRouteFile` is N/A: nothing in explore reads it.
  - **N/A: naming `codegraph_node` only when it is served (#2783's fourth
    rule).** colby's trim footer and dynamic-dispatch note name
    `codegraph_node` only when `tools/list` shows it, because its default
    surface leaves it out. The port's default surface lists it (explore, node,
    search and callers), so the two agree by default; under a
    `CODEGRAPH_MCP_TOOLS` allowlist without `node` the port still names it.
  - **ALREADY-HAVE: a fragment does not spend the oversize guarantee (#2783's
    second rule).** colby's `shrinkCluster` keeps its first-ranked member
    however big and drops the members after it that overrun the cap, so a
    one-line search hit could take that guarantee and price out the function
    the query named, or, in a file asked for by path, every definition; the
    rule keeps the dropped member, windowed, when what was kept renders under
    700 characters. The port's `shrink_to_members` drops no member the query
    asked for (every named member, entry point and chain step is protected):
    when those overrun the room it gives up the shrink and windows the
    cluster from its head (CG-30), which starts at the first definition. So
    the named function and the file asked for by path render, as colby's
    tests for the rule expect, without it. The rule becomes reachable with the
    `shrinkCluster` member rule below and is left for that round.
  - **A cut note is written only where its follow-up reads back (#2783's third
    rule).** colby's note names the file's path whatever it holds, in its
    per-symbol view too. The port writes it only when its own explore, sent the
    follow-up, would read it back as that file and exactly that line range, with
    no other word left over; elsewhere the hole keeps a bare `... (gap) ...`
    marker. That leaves out every path but the last in path order among paths
    that differ only in case, a root path under four characters, a path opening with a quote
    or bracket explore strips when what is left also names another file, and a
    path holding whitespace that text output writes as it is, since the port's
    explore splits a query there.
  - Within a `#### <file> — <symbols>` source header, the symbol list ordering
    can differ (the port sorts by start line; colby uses subgraph insertion
    order). Same symbols, same set.
  - The mini corpus lands in the <150-file tier (13000-char cap, files small
    enough to render whole, `includeRelationships/AdditionalFiles/Completeness/
    BudgetNote` all off), and colby itself emits none of the gated sections.
  - **DEFER: upstream's `shrinkCluster` member rule (CG-27).** When a
    protected member of a cluster overruns its room, the port's
    `shrink_to_members` gives up on the cluster and windows its head, while
    upstream's `shrinkCluster` (`tools.ts` b635dd46 6849-6866) skips that
    member once something is kept. On a factory-closure file (one function
    spanning the file around the closures a query names, upstream's
    `explore-factory-closure` fixture) the port therefore renders fewer of the
    inner closures. Porting the rule alone breaks the
    `explore_named_definition_line_always_renders` golden test and still loses
    `refreshMetrics`. Measured on 2026-12-11 (`01e9c23d`): the port renders 4
    of the fixture's 13 closures (lines 24, 39, 100 and 152); with the skip
    alone it renders 7 (24, 152, 160, 269, 334, 342 and 354) but drops
    `refreshMetrics`: adding `refreshMetrics` (line 100, 47 lines) to the five
    members already kept brings them to 5,636 rendered characters, over the
    5,463 room. colby keeps it because `shrinkCluster` prices members on their
    raw source and keeps more of them, and its ceiling window then cuts the kept
    set down around `focusLinesOf`, the first lines of the most important
    members. The port prices members on their rendered windows (#2062) and has
    no window after the shrink, so porting the rule needs that mechanism too,
    and the fragment rule above with it.
- **The one-symbol answer of `codegraph_explore` (`337a41f5`, #3407) is
  colby's, with these differences.**
  - KEEP-RUST: a line's text is quoted, and a file read for uses no edge
    records, only when the port proves the file inside the project and the
    same as the index holds (`project_source`: the indexed size and mtime, or
    else the content hash), within the project's file-size limit. colby reads
    the current disk and quotes a file unless it finds it changed, so a file
    the index has no record of, or one it cannot compare, is quoted by colby
    and listed by its locations alone by the port. Either way a file changed
    since the last sync is listed by its locations alone, and a definition
    whose file changed hands the query to the ranked answer.
  - KEEP-RUST: `CODEGRAPH_EXPLORE_ONE_SYMBOL` is read once when the process
    starts (`codegraph explore`, `serve`, the daemon), where colby reads it on
    every call; a daemon's sessions follow the environment the daemon was
    started with.
  - A cut body's note names its follow-up only where it reads back, as the
    ranked answer's windows do (above); elsewhere the body ends with the bare
    `... (gap) ...` marker and the answer points to `codegraph_node`. Rust's
    default tool surface lists `codegraph_node`, so the note's `(or
    `codegraph_node`)` is always written, where colby writes it only when the
    tool is served.
  - The parked references by name come from one scan of the name index
    (`idx_unresolved_name`, schema 10), where colby probes its `name_tail`
    column (`unresolved_refs_by_name_tail`). Both read the references the
    resolver could not tie to any definition by their tails, and the tails
    differ for a `references` reference written as a path. The port's shared
    tail function (`reference_name_tail`, the one its sync retries key on)
    takes the stem of the path's last segment, so a Liquid
    `{% render 'price' %}` (`snippets/price.liquid`), a route's module
    reference (`lazy-import:./pages/Team`) and a path with no extension
    (`lib/helper`) end in `price`, `Team` and `helper`. colby's
    `referenceNameTail` gives them `price.liquid`, `module:Team` and the whole
    `lib/helper`. So for those names the port's answer lists such references
    among the ones it could not tie to a definition, and colby's does not.
    colby also parks a reference made through a project module's import
    binding under that module (`importBindingTail`): after
    `import * as NS from './ns'`, `NS.make` waits under `module:ns`, so
    colby's answer for `make` leaves it out, where the port's tail is `make`
    and its answer lists it. The difference is the tail function's and
    predates the answer: the port's sync lets these references wait under
    the stem in its ports of #2403 and #2422.
  - Comments and strings are read with colby's table of languages; CFML,
    which colby reads as `cfscript`, is scanned as written in the port, since
    its tag files are no script, so a comment naming the symbol there counts.
  - The answer has no explore-diagnostics record (colby's `finishDirect`):
    the port has no diagnostics sidecar. With `CODEGRAPH_DEBUG=1` the name
    lookup's time goes to the debug log.
  - While auto-sync is recovering or disabled, colby refuses explore's ranked
    answer too when a file it names changed (#1959: the ranked answer's
    paths go through the same check). The port's ranked answer keeps its
    per-file drift gate instead, serving or omitting current bytes under the
    staleness banner. So a one-symbol query whose definition's file changed,
    which both hand to the ranked answer, is refused by colby and answered by
    the port.
- **`codegraph_files` refuses a format it does not know (`17d5426d`).** An
  absent, `null` or empty `format` is the tree to both. Any other value that is
  not one of the four format names, a number or a boolean included, is an
  `isError` result naming the formats in the port (`handle_files`,
  `crates/codegraph-mcp/src/engine.rs`), where colby's format switch falls back
  to the tree for it ([MCP reference](../mcp.md#tool-usage-notes)).
- **CLI `files --json` prints `[]` when the filters leave no file.** colby
  prints `ℹ No files found matching the criteria.` before it reaches its JSON
  branch (`src/bin/codegraph.ts` @ `461a5d87`), so its `--json` output is then
  not JSON. The port's `[]` predates the `--tests` and `--no-tests` filters
  (`b6ea6179`), which make the case easy to reach; the text formats print the
  same line as colby
  ([CLI reference](../cli.md#codegraph-files--list-indexed-files)).
- **`codegraph_status` Database size MB can differ by rounding.** colby reports
  `fs.statSync(dbPath).size` (`reference/colby/src/db/index.ts:177-180`); the
  port reports the same on-disk file size. The byte count drifts only because
  colby checkpointed its WAL before the capture (0.14 vs 0.15 MB). The other
  status lines of the golden — counts, backend, journal mode, nodes-by-kind,
  languages — are byte-identical. The three version lines that follow the
  backend (`737ee961`) name the CodeGraph and extraction version of the build
  that runs, so the golden's comparison replaces their values with placeholders
  and checks them against the crate and extraction version apart
  ([`equivalence.md`](../equivalence.md)).
- **`codegraph_status` words two coverage lines its own way (`7889da66`).**
  colby's `**No symbols from:**` line puts `⚠` before the languages; the port's
  names the languages right after the label. After the pending changes the port
  also gives the warnings CLI `status` gives for files whose symbols are
  missing, each starting with `⚠`, including files the index could not read
  (`FilesMissingSymbols`, `crates/codegraph-graph/src/index_health.rs`); colby's
  tool has no such lines.
- **`status` and `codegraph_status` judge a language without symbols by its
  files with no recorded error (`7889da66`).** colby counts every file of a
  language, so a language whose only file failed to parse is one that yielded
  no symbols: `status` warns that its parser may not be working, lists it in
  `unparsedLanguages` and in `**No symbols from:**`, and `status --strict`
  fails. The port leaves files whose parse failed and files the index could not
  read out of that judgment (`LanguageCoverage::of`, `index_health.rs`): they
  have warnings of their own, and, by the owner's decision, one bad file should
  not fail a whole project; the warning names only the files the judgment
  counted. The row counts, `filesByLanguage` and
  `parsedFilesByLanguage` still count every file
  ([CLI reference](../cli.md#codegraph-status--files-missing-their-symbols)).
- **The git-worktree-mismatch warning is decided without git.** This entry
  once said that `codegraph_status`, the read tools and CLI `status` omitted
  the warning because no surface called the ported probe (rows 76 and 129 of
  [`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md)). They now give
  it, in colby's words for each reader (`sync/worktree.ts` @ `461a5d87`), and a
  session proxied to a daemon gives it too ([`mcp.md`](../mcp.md#an-index-from-another-git-worktree)).
  colby asks git (`rev-parse --show-toplevel` and `--git-common-dir`, 5 s
  each); the port reads fixed `.git` names and compares a worktree's `gitdir:`
  line with the index root's git directory as a path, never opening what it
  names. The port also says nothing when the index holds files under the
  worktree's folder, where colby warns; indexing skips a nested worktree whose
  `gitdir:` runs through `.git/worktrees/` whatever the ignore settings, so the
  index holds such files only for a worktree made another way, such as with
  `--separate-git-dir`, that the main checkout does not ignore. A layout this
  reading cannot tell from another repository, such as a `.git` that is a link,
  counts as a repository of its own: no warning, and for an explicit
  `projectPath` the not-indexed error
  when the index holds none of its files. So does a worktree nested in an
  index root that is itself a linked worktree of a common directory not named
  `.git` or `*.git`: the root's `.git` file names `<common>/worktrees/<name>`,
  which the port reads as a worktree's folder only under a common directory so
  named, since a separate git directory may sit in a folder named `worktrees`
  too; colby asks git for the common directory. The port's streamable-HTTP
  server has no start folder, so it gives the warning only for calls with
  `projectPath`.

These are Tier-2 text-formatting differences (identical input schemas; equal
output structure), not Tier-3 allowlist rules: they do not change a value the
oracle compares on the SQLite golden surfaces.

## Nix option paths in symbol lookups

colby's `findAllSymbols` (`src/graph/named-symbol-flow.ts` at `e8ddc4e2`, added
with the Nix support of `7f325134`, #1190) reads a dotted lower-case token such
as `xdg.configFile` or `launchd.user.agents` (`/^[a-z][\w'-]*(?:\.[\w'-]+)+$/`)
as a Nix option path first: the declaration `options.<token>`, then the node
named `<token>`, then at most 12 nodes whose names start with `<token>.`
(`getNodesByNamePrefix`, an index range scan). It answers with the first ten
distinct Nix nodes among them, and falls through to its ordinary lookup when
there is none. colby's callers, callees and impact tools and explore's exact
targets for a dotted token use it (`tools.ts` at `e8ddc4e2`).

The port reads the convention in the same places, through one function
(`nix_option_nodes` in `crates/codegraph-graph/src/symbol_lookup.rs`, over
`Store::nodes_by_name_prefix`): explore's named symbols and Flow, and
`codegraph_callers`, `codegraph_callees`, `codegraph_impact` and explore's exact
targets (the MCP engine's `find_all_symbols`). The CLI's `callers`, `callees`
and `impact` take it too (`crates/codegraph-cli/src/symbol_targets.rs`), where
colby's CLI lookup (`lookupSymbolNodes`) has no Nix branch, so the CLI names
the same nodes as the MCP tools. `codegraph_node` reads the token as a
qualified name, as colby's does. On `7f325134`'s first fixture
(`options.launchd.user.agents` declared in `modules/launchd.nix`, written as
`launchd.user.agents.yabai` in `modules/yabai.nix`), MCP `codegraph_callers`
and `codegraph_impact` for `launchd.user.agents`, which answered "not found" up
to v0.57.1, name the declaration and the write site, and so do the CLI's
targets (`x14_an_option_path_names_its_nix_nodes_in_callers_and_impact`,
`crates/codegraph-cli/tests/probes/main.rs`).

The mini golden holds no Nix file, so the Task 22 tools stay byte-identical on
it.

## Qualified symbol lookups

colby's matcher (`matchesSymbol`, `qualifiedSymbolMatches` and
`goPackageReader` in `src/graph/symbol-lookup.ts` and `src/graph/go-package.ts`
at `461a5d87`) is ported in `crates/codegraph-graph/src/symbol_lookup.rs`, and
the MCP tools, explore and the CLI read a written name through it. The
differences:

- **A Go `package` clause is read only from a file the index still holds.**
  colby reads the head of the file on disk now, refusing only a path that
  leads outside the project. The port reads it only from a file inside the
  project through its links and proven the same as the index holds: the MCP
  engine through the source probe its views use (the same size and
  millisecond mtime, or the same content hash), the CLI when the size and
  mtime are the indexed ones. A Go file edited since the last sync, rewritten
  by a checkout (for the CLI), unreadable or linked out of the project
  declares no package, so `gin.Context.Next` for a root package resolves only
  after `codegraph sync`, and a package qualifier is judged by the path.
- **A Lua or Luau member is named by its module's file and folders**
  (KEEP-RUST). colby's matcher lets a path qualifier name a type member only
  in Rust, Python and Go (`PATH_MODULE_LANGUAGES`,
  `src/graph/symbol-lookup.ts:64` and `:137` at `461a5d87`), or when the
  qualifier is the member's own type. A Lua or Luau module is a file
  returning a table under a local name, so Kong's
  `function _REQUEST.get_raw_path()` in `kong/pdk/request.lua` (line 437) is the
  method `_REQUEST::get_raw_path`, and
  `function M.fetch()` in `src/net/http.luau` is `M::fetch`; colby's matcher
  names nothing for `kong.request.get_raw_path`, `request.get_raw_path`,
  `http.validate_http_token`, `net.http.fetch` or `http.fetch`, since the
  table's local name is never the file's. The port reads Lua and Luau as it
  reads those three, so their module-table functions are named by the file
  and folders their users import them by, as they were by the MCP engine's
  own matcher before this port, which let a path name a member in every
  language.
- **A single colon reads as a scope in every language, after the name as
  written** (KEEP-RUST). colby v1.6.4 reads a single colon as part of the name
  in every language, Erlang included: a name holding no `::`, `.` or `/` is
  not qualified (`isQualifiedSymbol`, `src/graph/symbol-lookup.ts:34-35` at
  `461a5d87`, and the same test in `findSymbolMatches`, `src/mcp/tools.ts:9106`,
  and `findAllSymbols`, `src/graph/named-symbol-flow.ts:75`), and the matcher
  and `lastQualifierPart` split on `::`, `.` and `/` only (`:41`, `:98`), so
  the `mod:fn/3` that its arity comment names (`:80`) keeps the colon in the
  name and matches no `mod::fn/3`. The port matches a name as written first,
  so a name holding a colon of its own selects its definition as colby's
  does: an Objective-C selector (`View.initWithFrame:style:`), a TypeScript
  event key (`user:created`, not also a `created` in `src/user.ts`), or a
  Kong admin route by its qualified name
  (`api_routes./upstreams/:upstreams/targets/:targets::PATCH`). When the name
  as written selects nothing, the port reads each single colon as `::` in
  every language and applies the same scope boundary, path rules and package
  stage, so `Account:deposit` names `Account::deposit` and never
  `OldAccount::deposit`, and the exact-name fallback keys on the part after
  the last colon, so Kong's `Schema:validate`, which the search ranks below
  its top 50, is found. These are native spellings: an Erlang remote call
  `my_server:start/0`, a Lua or Luau method `Account:deposit`, a Python entry
  point `pkg.mod:attr` (`http.client:HTTPResponse`). The name as written is
  tried against the whole project, every language at once: when a node of
  any language is named exactly so, such as a TypeScript event key
  `'user:created'`, the colon reading does not run, so a Lua or Luau
  `function user:created()` or an Erlang `user:created` written without its
  arity is not found by that native spelling in the same project; write
  `user::created` or `user.created` there. The path rules hold for a colon
  spelling as for a dotted one: outside Rust, Python, Go, Lua and Luau a file
  or folder names no type member, so gson's
  `JsonPrimitive.java:getAsBigInteger` (and
  `JsonPrimitive.java.getAsBigInteger`, in colby too) names nothing, where the
  MCP engine's matcher before this port found `JsonPrimitive::getAsBigInteger`
  only because the `java` folder of `src/main/java/` stood for the `.java`
  qualifier; `JsonPrimitive:getAsBigInteger` or
  `JsonPrimitive.getAsBigInteger` names the method, and a C# or Swift
  `File.ext:member` is written the same way. The MCP engine's own
  matcher before this port split every colon in every language, with a
  substring test that also took `OldAccount::deposit` for `Account:deposit`,
  and v0.56.0 finds `pkg.cli:main`; reading the colon as colby does would lose
  names those versions find. `codegraph_node`, `codegraph_callers`,
  `codegraph_callees`, `codegraph_impact` and the CLI's `callers`, `callees`
  and `impact` read a name holding a single colon so (the CLI read
  `my_server:start` and `Account:deposit` as bare names before this port, and
  answered "not found"). Explore's named symbols and Flow take a query's
  words only when they are identifiers joined by `.` or `::`, as colby's do,
  so a word holding a single colon names no symbol there.
- **A node is named by its whole qualified name** (KEEP-RUST). colby's
  matcher takes a qualified query only for a node whose name is the query's
  last part (`src/graph/symbol-lookup.ts:101-102` at `461a5d87`), so a route
  whose name is not that part is found by its name alone (`GET /login`). The
  port's lookup also takes, as written, every node whose qualified name is the
  query, beside the matcher's selection: an Express route
  `examples/auth/index.js::GET:/login` (named `GET /login`), a Go route
  `http/triv.go::route:/flags` (named `ANY /flags`), a file by its path, a
  Java import by its stored qualified name. `codegraph_node`,
  `codegraph_callers`, `codegraph_callees`, `codegraph_impact`, the named
  symbols of `codegraph_explore` and the CLI find them so. Before, the MCP
  tools answered "not found", and the CLI's fallback below found such a node
  only when the search's top 50 hits held it.
- **The CLI keeps two rules of its own around the matcher**, which colby's CLI
  lookup (`lookupSymbolNodes`) has neither of. A GDScript `Class.member` whose
  `Class` is a `class_name` names the member in that class's file alone,
  written `Class.member`, before the matcher runs, unless a node is named the
  whole query: the matcher reads a folder named for the class
  (`enemies/Goblin/`) as a path qualifier and would also take a helper
  script's member of the same name beside it. When the class's file defines no
  such member, or the name is written `Goblin::attack`, the name goes to the
  matcher, which can then take the helper script's function, as the MCP tools
  do (`Goblin.think` names the `think` of `enemies/Goblin/goblin_ai.gd`, where
  the CLI answered "not found" before this port). When the matcher names
  nothing for a qualified name, `callers`, `callees` and `impact` keep the
  search's hits named exactly so, whose qualified name is the query, or whose
  name ends with `.<query>` or `::<query>`, and read a Godot resource path as
  before (`symbol_matches` and `exact_or_top_matches`).
- **A bare name in callers, callees, impact and the CLI comes from the
  search's top 50 hits.** colby's `findAllSymbols` and `lookupSymbolNodes`
  take every definition of a bare name from the exact-name index. The port's
  `codegraph_callers`, `codegraph_callees`, `codegraph_impact` and the CLI's
  `callers`, `callees` and `impact` keep the hits named so among the search's
  top 50, as before the matcher was ported, so a name with more definitions
  than that is answered from the 50 the search ranks first. `codegraph_node`
  and explore's named symbols and Flow take every definition, as colby's do.
- **The viewer's flow search reads no `package` clause.** `/api/flow` resolves
  a Go name by its path alone; explore's Flow reads the clause through the
  MCP engine's source probe.

## `codegraph context` (Tier-2 content differences)

`codegraph context <task...>` follows colby's `codegraph context`
(`src/bin/codegraph.ts`, `src/context/`; `b635dd46` plus #2428 from
`e8ddc4e2`): the same flags, the same defaults (`maxNodes` 20,
`maxCodeBlocks` 5, `maxCodeBlockSize` 1500, `searchLimit` 3,
`traversalDepth` 1, `minScore` 0.3, code on), the same error sentences,
Markdown sections and JSON keys, and `--max-nodes` read as `parseInt` reads
it. For the mini corpus's `Counter add runDemo` (the CLI test's snapshot) it
prints what colby's `e8ddc4e2` build prints, byte for byte. What it lists can
differ:

- The entry points are the first three matches of the Rust explore search
  (colby's high-value kinds, the identifier-segment seeds), not colby's
  multi-channel `findRelevantContext` search (exact names, definition
  prefixes, camelCase and compound-term channels, the test-file and
  multi-term re-scoring, the core-directory boost of #2575 and #2785, the
  `minScore` floor). From them the port walks the way `findRelevantContext`
  does, at context's limits: the type hierarchy, a one-hop walk over every
  edge kind onto the high-value kinds, the node budget, the per-file and
  non-production caps, and the edges among the kept nodes.
- The low-confidence note is colby's rule (no entry point corroborated by two
  query terms or named as a distinctive identifier), applied to those entry
  points.
- A code block whose file changed after its last sync is left out, and a
  `warning:` line on stderr names the file; colby slices the current file at
  the indexed lines. The same kind of line says so when the engine reports
  auto-sync recovering or disabled. stdout does not change.
- Lengths and the 1500-unit cut count UTF-16 code units, as colby does; a cut
  that would split a surrogate pair stops before it.
- Errors print with the CLI's `Error: ` prefix where colby prints `✗ `; an
  index that is missing or not readable reports the shared lifecycle message,
  which for a missing index begins with colby's sentence. A missing `<task>`
  is a clap usage error (exit status 2; colby's commander exits 1).
- CLI only. colby's other entry point is its JavaScript library API
  (`CodeGraph.buildContext`); neither side has an MCP context tool.

## `codegraph implementations` (Tier-2 content differences)

`codegraph implementations <symbol>` follows colby's command (`08b187aa`,
`src/bin/codegraph.ts` @ `461a5d87`): the same lookup, `--file` and `--depth`
rules, the same hierarchy walk and bounds, and colby's JSON fields. The
differences:

- **The `[test]` reading reads only a file the index still holds.** colby
  reads the current file on disk, at any size and wherever a link takes it.
  The port reads a file only when it lies inside the project through its
  links, is within the project's `indexing.max_file_size` and at most
  256 KiB, and has the size and modification time it was indexed with or,
  failing that, the content hash; any other file is judged by its path and
  qualified name, so a mock in a `#[cfg(test)]` module of a file whose
  content changed since the last sync is not marked until `codegraph sync`
  runs, and a module file whose parent declares it under `#[cfg(test)]` is
  judged by its own path when the parent is over `indexing.max_file_size`,
  as explore's blast radius judges it. In a file it reads, the port finds a
  module and its `cfg` as explore's blast radius does, from the syntax tree
  where colby reads lines, with the differences listed for
  `codegraph_explore`'s Rust test reading under
  [Task 22](#task-22--mcp-tool-output-tier-2-text-formatting-differences).
- **An unknown name is answered as `callers` answers it**: exit status 1 and
  ``Error: Symbol "X" not found. Run `codegraph search X` to search for fuzzy
  matches.`` on stderr. colby prints `Symbol "X" not found` with up to three
  suggestions on stdout and exits 0.
- **A name that is not a type keeps `--json` output JSON**: an answer with no
  definitions whose `note` is the sentence colby prints as text.
- The text answer writes ` - ` where colby writes ` — `, pads the kind to 12
  columns where colby pads it to 10, and starts the line for an unmatched
  `--file` with `Note:`, as `impact` does, where colby starts it with a warning
  glyph; it prints the not-a-type sentence without colby's info glyph. JSON
  carries `file` and `note` as `null` when they are not set, where colby leaves
  them out.
- `--file` has no `-f` short form, as on `callers` and `impact`.
- colby reads `--depth` with `parseInt`, from its leading digits: `3abc` and
  ` 3` read as 3, `1e3` as 1 and `2.5` as 2, a negative value, 0, an empty
  value and one that does not start with a number read as 1, and a value above
  6 reads as 6. The port reads 0 as 1 and a value above 6 as 6 too, and every
  other value in that list is a usage error (exit status 2). `+3` reads as 3
  in both.

## Custom Lua module loaders (Rust-original, #1617)

colby issue #1617 asks for Lua loader functions (`{"lua": {"loaderFunctions":
["Require", "Include"]}}`, a game client calling `Require("Script/…/X.lua")`
691 times) and has no implementation in colby, so every rule of the port's
[custom Lua module loaders](../cli.md#custom-lua-module-loaders-lua) is its
own (OD-11). Against the issue and colby's `require` handling:

- The JSON object is read from `.codegraph/codegraph.json`, where this port
  reads `codegraph.json` for its extensions too; the issue's file sits at the
  project root.
- The `[lua]` table of `config.toml`, its per-key precedence over the JSON
  object, and `APP_CONFIG` replacing the project's `config.toml` have no colby
  counterpart.
- `module_roots` is this port's reading of the issue's "any configured
  roots": the roots are looked in first, in the order written, each
  candidate in turn, and colby's whole-project suffix search follows. They
  order a `require` as well as a loader call.
- A loader name may be dotted (`Script.Load`), is matched case-sensitively
  by the call's whole path of names, and must follow the Lua name rule; a
  root must be a project-relative folder (`.` is the project root). An
  invalid element is dropped with a warning, the tolerance colby's
  `project-config.ts` applies to its own keys.
- A loader call is an import exactly where this port makes a `require` one,
  outside the bodies of named functions (anonymous callbacks included); in a
  named function's body it stays a call, as a `require` there does here and
  in colby, so not every one of the issue's call sites becomes an import.
- A literal carrying an extension (`Script/Foo.lua`) is read as the file path
  it is written as only in a project with `[lua]` settings, and only a Lua or
  Luau file answers it (OD-B83); colby's `resolveLuaRequire` turns every dot
  into `/`, so without settings `require("foo.lua")` stays the module
  `foo/lua` here too.
- A call through a `local` alias of a loader call is followed only for a
  loader whose name colby's alias rule reads beside `require` (`myRequire`,
  `reload_module`); following other loaders' aliases is left for later.

## Kept different on purpose (KEEP-RUST)

Where the port reads a shape differently from colby on purpose, the decision is
listed here with the module that carries it; the behavior itself is described
in the language rows of [`languages.md`](../languages.md), the corpus sections
of [`equivalence.md`](../equivalence.md) and the module docs. Each one leaves
a guess unresolved, gives the same graph whatever order the files were indexed
in, reads the source as it is written where colby misreads it, follows a
grammar or extractor shape that is not colby's, or, by the owner's decision,
records what colby does not or skips what colby reads. None is a Tier-3
rule: the goldens pin this port's own output, these differences included. A
difference of mechanism alone, which gives colby's result (one scan in place
of a regex compiled per name, a per-pass memo, a pattern rewritten for Rust's
regex engine), is not listed.

Where colby's side of an entry changed in upstream's `v1.6.4` range, the entry
says so and names the rows of
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md) that found it
("v1.6.4 audit row N"). The port's side is described as at `v0.56.0`; where
the audit found an entry's account of it out of date, as for
`codegraph_status`'s worktree warning under Task 22, the entry was rewritten
to match.

### Resolution

- **Receiver words (#226, OD-8).** A method call on a receiver nothing types
  binds a single or best candidate only when the receiver shares a word with
  the owner, where colby guesses. For the untyped-receiver languages (Ruby,
  CFML, Objective-C, PHP) colby's owner-word rule also admits one
  (`name_matcher.rs`). Since `7cceba52` colby also declines a standard-library
  method's guess (`setdefault`, `getOrElse`, `put` on a `var`) unless the
  receiver names the owner, in Python, Scala and Java as in Go, Rust, Kotlin,
  C#, VB.NET and Dart; for other names it still guesses (v1.6.4 audit row 77).
- **Nested receivers (#1496, G14, OD-8).** A call down a longer chain
  (`a.b.c()` outside TS/JS, and TS/JS `this.a.b.m()`) keeps its last receiver
  segment (`b.c`, `b.m`) where colby records the bare method name. A TS/JS
  chain rooted at a name (`holder.values.get()`) is no difference: both engines
  keep it whole (v1.6.4 audit row 53). Scala, Swift and Go read colby's link
  back from the source and hold the result to colby's chain rule
  (`scala_scope.rs`, `swift_scope.rs`, `go_packages.rs`). For Kotlin and Python
  colby's side has changed: since `01e0ac3a` (v1.6.4 audit row 88) colby keeps
  a Kotlin receiver chain of up to four segments whole (`KOTLIN_RECEIVER_CHAIN`
  in `tree-sitter.ts`), and since #1926 (`642c7bb3`, before the v1.6.4 range;
  B 72 of the 2026-10-22 audit) it keeps a Python chain whole, as rows 191 and
  200 found. For those chains the port's kept `b.c` is the side that guesses.
  A TS/JS chain rooted at `this` through more than one field
  (`this.a.b.m()`) still gets colby's bare name. A subscript in such a chain
  is no difference since `449eefa7` (B-TS3): both engines record an element
  of a field (`this.items[k].m()`) as `this.items[].m`, a field named by a
  string key (`this['svc'].m()`) as `this.svc.m`, and nothing for any other
  subscript. A C++ call
  chained on another call's result (`f->item()->Touch()`), which colby encodes
  as `f.item().Touch` (#645), keeps only the method's name here; the resolver
  reads the chain back from the source at the call's column and types it from
  the inner call's written return type (`cpp_chains.rs`, #2532), at any
  length, where colby's encoding leaves a chain of three calls untyped. A C++
  member chain (`options.cf_paths.emplace_back()`), kept here as
  `cf_paths.emplace_back`, is read back from the call's column the same way
  and typed member by member as colby types it (`cpp_members.rs`, #2626,
  #2627, #2628).
- **Rust calls that lost their receiver (P15, the Rust half of #2167, OD-8).** A
  call the extractor recorded under a bare name binds only a same-named method,
  never through a `use`, a fuzzy guess or a std method's name; a bare `Ok`,
  `Err`, `Some` or `None` is the prelude's unless a `use` in scope imports a
  project variant (`name_matcher.rs`, `rust_lexical.rs`). Since `v1.6.4` the
  difference runs both ways: colby reads more Rust receivers, from the source
  text at a bare-named call's column (`8fdc8a1e`, v1.6.4 audit row 26) and
  from the chain a reference keeps (`9c4794d6`, `2b5adb3a`; rows 38 and 231),
  and it refuses two guesses the port still makes, a self-less associated
  function reached through method syntax and a by-name guess into an `impl` of
  an outside trait unless the receiver is named after the type (`be3a0e08`,
  row 273). A call written in an expression macro's arguments (`format!`,
  `assert_eq!`, `vec!`, #3384) is named as the same call outside a macro, so
  it keeps the port's receiver naming, not colby's longer chains
  (`lang/rust_macro_calls.rs`).
- **Python callable attributes (#3350).** The upstream
  `pythonSelfCallReaches` checks whether an assignment keeps a candidate
  under its own name. Here a direct `self.callback = helper` can also link
  `self.callback()` to `helper` when the assignment uniquely identifies a
  top-level function in the file or in an explicitly imported module.
  Locally shadowed names, conflicting bindings and arbitrary call results
  give no such target. See `python_globals/scope/attributes.rs` and the
  `py_self` probes.
- **Untyped Python method values (#2218, OD-8).** `self.store.fetch` stays
  unresolved even when one project method bears the name (`member_value.rs`).
- **Python calls through module-level instances (#2608, KEEP-RUST).** A call
  through a module-level instance of its own file (`_svc.delete(obj)` after
  `_svc = SceneService()`) reaches the class's method only when every binding
  of the instance in its module is a whole constructor call and the bindings
  and production writes construct one class (`python_globals.rs`). Colby also
  types an instance by an annotation over another value (`_svc: Service =
  make()`) or one bound to `None` and rebound under `global`, and one several
  classes construct by the nearest declaration they share. Colby reads the
  bases through the class file's imports and an attribute or property of the
  member at each class it walks. The port reads each base as the file of the
  class naming it binds the name (an import of it, else the one class of the
  name the file declares; a dotted base whose root an import binds, as that
  import reaches it, nothing when it leaves the project; `import a.b` binds
  `a` but reaches only the names under `a.b`, so `pkg.Base` after `import
  pkg.mod` gives nothing; an import the file's import table does not record,
  such as a later module of `import os, logging.handlers`, an `import` under
  `try:` or after `;`, or a name after a backslash continuation, binds its
  names all the same and, as which module it reaches is not read, gives
  nothing, except that a plain name the file also declares a class of, such
  as a fallback `class Handler` under `except ImportError:`, is that class,
  while after a recorded `from logging import Handler` the same fallback
  gives nothing) and an attribute of the member at each class it
  walks, as colby does; it also takes the one project class of a name nothing
  in that file binds, leaves the call untyped where several modules declare
  such a name or two bases give different methods (colby follows its walk's
  order), and reads a property on the method it finds. Where the
  instance types nothing, colby goes on to name matching and the port to its
  receiver words (above). The port reads each instance across its module once,
  so a module holding more than 64 module-level variables built by a
  constructor-like call or bound first in a `__main__` block types no call
  through any of them; colby has no such bound. The commit's method-value half (a nested `def` or
  `class` of the name shadowing the global, a class without the member leaving
  the value unknown) is not taken: a method value through a module global keeps
  its earlier reading (`member_value.rs`).
- **Python base lists (#3001, #3000, #2998, #3105, #1935; KEEP-RUST).** A
  class's base list is read as colby's `pythonBaseList` reads it, to the `)`
  that closes it and past a PEP 695 type parameter list, with these
  differences (`python_base_list.rs`). Strings are blanked as well as
  comments, so a `#` or a bracket in a string neither ends nor opens
  anything, and a backslash continuation, before the list or inside it, is
  white space; a head over 16 KiB reads as having no bases. Each top-level
  item is read by its shape, where colby's word reading takes every word of
  the list: a subscript of a subscript (`Base[int][str]`) or any other
  computed base gives the walk no supertype; a factory base (`X.f(A, key=B)`)
  gives `X` and its positional name arguments only; a call of a plain name
  gives its positional name arguments and not the function
  (`with_metaclass(Meta, Base)` gives `Meta` and `Base`, colby's also
  `with_metaclass`). The bases a call through an instance or a method value
  reads (`member_value::python_bases`) take a factory base's class and
  arguments too, as the class-name walk does; colby's `pythonBases` takes
  none.
- **C# extension methods (W3-05c, owner 2026-10-11, OD-8).** A call on an
  outside type reaches the one project extension method in scope that takes it
  as `this` (`csharp_extensions.rs`). colby resolved no extension method when
  this was decided; since `092e6cf8` (#3170), `73d57959` (#3313) and `70decd12`
  (#3390) it resolves them, tiered by the `this` type (the receiver's own type,
  then a base or interface the project declares, then `object` or the method's
  type parameter), with the argument fit and the `out`/`ref` arguments choosing
  an overload. The premise of this entry no longer holds; the port's rule covers
  outside and keyword-typed receivers and wants one candidate (v1.6.4 audit rows
  202, 229 and 288, `PARTIAL`).
- **A C# method group's member is looked up as C# looks it up (#3391).** A
  method group through a receiver (`Task.Run(worker.Run)`, `Action a =
  v.Value;`) is walked from the receiver's type through its bases, by name, up
  to 40 types, to the nearest level where a type declares the member's name:
  a method there is the group; a property, field, constant or event there
  hides every method of the name its bases declare, and the value links
  nothing. Past the receiver's own type a class or struct walks its base
  classes only, as a class's members are its own and its base classes', and
  an interface its base interfaces; an explicit interface implementation
  (`int IA.Level`, `void IFoo.Stop()`) is no member of its type by its name,
  so a method group, a call through a typed receiver and a `this.` or `base.`
  call on the type reach the member its base classes declare, before any
  interface it lists, as C# binds them
  (colby's `resolveMethodOnType` takes the explicit implementation the type
  declares). Of namesake receiver types in
  different namespaces the one the file sees is walked when it sees exactly
  one; otherwise each is, and a value member any of them declares at a level
  hides (fail closed), as namesake bases at deeper levels also are. This is
  C#'s member lookup and hiding through inheritance
  ([§12.5](https://learn.microsoft.com/dotnet/csharp/language-reference/language-specification/expressions#125-member-lookup),
  [§7.6.2.3](https://learn.microsoft.com/dotnet/csharp/language-reference/language-specification/basic-concepts#7623-hiding-through-inheritance)).
  colby's `matchCsharpMethodGroup` hands the type to `resolveMethodOnType`,
  which takes a method the type declares, else one of its supertypes', and
  reads no property, field or event: on newtonsoft-large (`Src`, 4e13299d)
  colby 1.6.4 links 55 property reads (`v.Value`, `property.Value`), on a
  `JValue` or `JProperty` whose `Value` property hides it, to `JToken`'s
  `Value(key)` method, where the port links none. An event has no node, so
  the port reads it from the declaring type's source, and each C# file's
  surface row records the file's properties, fields, constants and events for
  sync
  (`csharp_calls.rs`, `csharp_types.rs`, `csharp_surfaces.rs`; probes
  `pr3391_a_property_hiding_a_base_method_is_no_method_group` and
  `pr3391_the_nearest_declaring_type_decides_a_method_group`, sync cases
  `csharp_hiding_property_leaves_past_the_tail_ceiling`,
  `csharp_hiding_property_appears_past_the_tail_ceiling`,
  `csharp_derived_method_hides_a_base_property_past_the_tail_ceiling`,
  `csharp_derived_method_leaves_a_base_property_past_the_tail_ceiling`,
  `csharp_hiding_event_leaves_past_the_tail_ceiling`,
  `csharp_hiding_event_appears`, and for the class-only walk, explicit
  implementations and namesakes the probes
  `pr3391_a_class_method_group_reads_the_class_and_its_base_classes` and
  `pr3391_an_explicit_interface_implementation_is_no_member_by_its_name` and
  the sync cases
  `csharp_hiding_property_becomes_an_explicit_implementation_past_the_tail_ceiling`
  and
  `csharp_explicit_implementation_becomes_a_hiding_property_past_the_tail_ceiling`).
- **A test's NestJS bootstrap (W7-02b).** A `NestFactory.create` in a test
  file (an e2e spec) with no `src/` segment above it belongs to the directory
  above its test folder, else the one holding it, and within one app the
  entry point's bootstrap decides over a test's: an e2e spec's
  `setGlobalPrefix('api')` names neither another integration app's routes
  nor the routes its app's own entry point serves. colby puts every such
  spec at the repository root and prefers a bootstrap that configures the
  app, so all of nestjs/nest's integration apps took one spec's `/api`
  (`nestjs.rs`).
- **A path two Next.js apps serve (W7-07).** When several Next pages serve
  one path (two apps of a monorepo each with `/login`), a navigation call
  goes to its own app's page: the app whose root is the longest one above
  the calling file. Several such pages, or none, leave the call unresolved,
  and no dynamic route stands in. colby keeps one page per path, the last in
  node order; the store returns nodes in insertion order, which a sync
  changes. A path one page serves binds as in colby, wherever the call is
  (`nextjs.rs`).
- **Expo Router screens by app (W7-08).** A navigation call matches only the
  screens of its own Expo app, the longest directory above an `app/` that
  holds the calling file, exact and dynamic alike; a file under no Expo app
  is not read, and a path two screens of that app serve (`app/index.tsx`
  beside `app/(tabs)/index.tsx`) stays unresolved. colby keeps one table for
  the project, reads every file and keeps the last screen of a path in node
  order, so in a monorepo a React Router app's `navigate('/')` reached the
  Expo app's `/` screen (`expo_router.rs`).
- **A path two React Router routes of one app serve (W7-09b).** A
  navigation call matches only the routes of its own app, as in colby, and a
  path two routes of that app serve (written twice, or the bare path two
  optional-parameter routes such as `/cart/:id?` and `/cart/:item?` shorten
  to) stays unresolved, with no dynamic route standing in. colby's
  `addRouteTo` keeps the first route of a path in node order, which a sync
  changes (`react_router.rs`).
- **A React Router route file nested past 256 levels (W7-09b).** The route
  scanner's two recursive steps, a unit (a bracket group, a string or
  template, a template hole, one character) and a JSX element, share a bound
  of 256 levels. A file that goes deeper yields no routes, those read before
  that point included, and names and hands over no route table (W7-09d): a
  parent route that was never closed would leave its children's paths wrong. No file runs the call stack out; colby's scanner
  recurses without a bound. The bracket, string and wrapped-call scanners in
  `js_scan.rs` keep their stackless walks and have no bound
  (`react_router.rs`).
- **A route table whose routes' references changed (W7-09d).** The pass
  that reconciles the routes of React Router tables after `post_extract`
  replaces a route the tables still give when its name, qualified name or
  references changed: it deletes the stored route, re-resolves the edges
  that reached it and inserts the new one with its references. colby's
  `reconcileCrossFileNodes` renames such a route in place and keeps its
  references, so when a table's first reader changes, say an earlier file
  stops handing over a table its own file maps inside `<Route
  element={<Layout/>}>`, the route keeps rendering outside the layout until a
  full index (`resolver.rs`, `react_tables.rs`).
- **A React lazy loader nested past 256 levels (W7-09c).** The loader
  readers follow a loader's arrays, destructuring patterns, wrapper calls
  and default objects 256 levels deep; a loader nested deeper links nothing
  (its route renders nothing of it, and a value it is the loader of renders
  none of its module), so no loader runs the call stack out; colby's readers
  recurse without a bound (`lazy_loader.rs`).
- **A path two TanStack Router routes of one app serve (W7-10).** A
  navigation call matches only the routes of its own app, as in colby, and
  a path two routes of that app serve stays unresolved. colby's
  `addRouteTo` keeps the first route of a path in node order, which a sync
  changes (`tanstack_router.rs`).
- **A framework resolution into a module that exports nothing (W7-10).**
  Whichever strategy chose a result, a framework resolver's included, it is
  dropped when its target sits in another file's ES module that has imports
  but exports nothing (`gate_js_visibility`); colby holds only name matching to
  such a module (`isVisibleAcrossFiles`). Every file the import resolver gives
  passes, as in colby, whose import answer returns before that check: a module
  path or a bare module (`import './setup'`, `export * from './fixA'`) and a
  namespace or default import's binding (`import * as ns from './fixA'`, colby's
  `resolveModuleImportToFile`) link a module that only imports and runs code.
  Letting framework results through was measured on LibreChat and
  typescript-large: every edge it added ended in a test file or a
  compiler-test baseline, React tags such as `<Wrapper>`
  and `<Icon>` bound to another spec file's function and navigations bound
  to a test fixture's route. The cost: a route of a router declared in such
  a module, a `main.tsx` that builds `createBrowserRouter([...])` or a
  TanStack code route tree and renders it, is reached by no navigation from
  another file (`resolver.rs`).
- **A default an export clause hands on (G24, OD-C172).** `import useToken
  from './useToken'; export { useToken as useInternalToken }` passes on the
  module's default, and the name binds only what the module states: the
  declaration `export default function X` writes, the module's own
  declaration at module scope that `export default X` or `export { X as
  default }` names, a declaration `module.exports = X` sees where it is
  written, or a Vue, Svelte or Astro file's component. Which declarations
  bind is read from the module's text, by its braces, since extraction
  names a function declared in another function, in an immediately invoked
  one, in a callback, in a statement block or in a `namespace` or `module`
  block, and a function expression's own name, as it names a top-level
  declaration, and makes no node for a block: a `var` binds in its function
  through any statement block, a function in a block binds there only (for
  `module.exports`, read as sloppy code, it is hoisted to its function, as
  Annex B reads it), and a function or class expression binds only inside
  itself; a `var` in a C-style `for` body (`for (let i = 0; i < n; i++)`)
  is read as bound in the body, so it does not bind. A node is the binding
  when it starts where such a declaration starts (a decorated class's at
  its first decorator) and extraction names it by no container, and only
  when one declaration at module scope binds the name: with two (two
  functions, two `var`s) no place in the file decides, and the name stays
  unresolved. A function in a named function (`App::useToken`) never
  binds. Where an apostrophe in JSX text, a JSX closing tag's `/`, a
  division read as a regular expression or a nested template hides a brace
  so that the braces the reader reads do not balance (a `}` that closes no
  block, a block that never closes), no declaration of the file binds, a
  top-level one after such text included; where they still balance, a
  declaration a hidden `}` moves into a block reads as nested, and one in
  an anonymous function or in an object's method passed to a call can
  still read as the module's. Written without semicolons in a `.ts`,
  `.tsx`, `.mts` or `.cts` file, a function or class on the line after a
  type argument list's `>` is a declaration, and after an arrow's `=>`
  (whatever type arguments come before it) or another operator an
  expression. Between two nodes of one start the node id decides; a
  function with overload signatures, or a function or class merged with a
  namespace or an interface of its name, is one binding. colby's
  `statedDefaultExport` takes the module's own binding first and then a
  member of another declaration of the name (`moduleBindingsFirst`, #2945),
  an object's method, a nested function or a namespace member; here the
  name stays unresolved (`import_resolver.rs`, `js_call_scope.rs`). colby's
  walk passes a default request on through `export *`
  (`findExportedSymbolWalk`), which in an ES module forwards every name but
  `default`; here a module that states no default of its own hands on none,
  though the module its `export *` forwards states one. A default import of
  the module itself still reads through `export *`, as in colby. Sync
  follows which declarations bind through the module surface lane
  (`module_surface.rs`), and which nodes of their names a container names
  through the nodes it compares before and after a change.
- **A component file's re-exports (OD-C172).** A Vue, Svelte or Astro file's
  `export { a as b }`, `export … from` and `export *` are read as
  TypeScript's, from its whole text, for every importer, and a default
  import of it, or a default handed on from it, is its component before any
  binding its script names as the default, as colby's `esmDefaultExport`
  answers; the extension is read in any case, and a script file whose
  extension is in capitals (`Comp.JSX`) is no component file. colby reads
  any file outside its case-sensitive `JS_FAMILY_FILE` as one, so a
  `Comp.JSX` file's default is its first component there. colby's `getReExports` caches a file's re-exports by its path but
  reads a file outside the JavaScript family in the language of whoever
  asks first, so a component importer read first leaves them empty for the
  run, and what they bind depends on the order files resolve in; here the
  path alone decides (`context.rs`, `snapshot_context.rs`,
  `synthesis/context.rs`).
- **A name or a path two Vue Router routes of one app carry (W7-11).** A
  navigation call matches only the routes of its own app, as in colby. Each
  table entry is a route of its own, listed once where it is written, its
  node named by its file, line and path, and a name or a path more than one
  entry of the app carries stays unresolved, two entries that repeat each
  other or share a line included. colby skips an entry whose path and name
  an earlier entry of its file gave, keeps the first route of a name or a
  path in node order, which a sync changes, and finds an entry's route by
  its path, so where one file declares a path twice, each name of that path
  goes to the file's last route of it. A `children` field is read only as
  an array written in place: after `children: kids`, colby's
  `indexOf('[')` reads the next array, a later entry's children, as that
  entry's too (`vue_router.rs`).
- **A Vue Router destination that is no whole literal (W7-11).** A
  navigation's destination is read only when it is whole: a string, a
  template whose holes fill whole segments, a conditional of them, or a
  local initialized to one, and of an object destination only the object's
  own `name` and `path`; a comment does not end the value (`'/' /* x */ +
  next` goes on). colby reads the literal heading an expression, so
  vue-element-admin's `replace({ path: '/redirect' + fullPath })` navigates
  to the `/redirect` frame, a hole sharing a segment (`` `/p-${id}` ``) as
  the segment, and the first `name:` or `path:` written anywhere in the
  object, inside its `query` or `params` too. The other routers read
  destinations as colby does (`route_href.rs`, `vue_router.rs`).
- **The component a Vue Router route names (W7-11).** A route renders what
  the router file's import of its identifier takes: a named import the
  module's node exported under that name, at its declaration or through an
  export list or the modules that re-export it (never a private declaration
  of the name, nor one nested in another declaration, which the module's
  text tells: the extractor marks a declaration inside an exported function
  exported; nor what `export default` declares, nor a `.vue` file's own
  export, whose template is no script), a default import the module's
  default export; a lazy `() => import(…)` renders the module's default
  export, a `.vue` file's own component. The
  route's reference to an identifier is named `component:<name>`, which
  only Vue Router answers: where the import names a module that is not
  found, or one holding no such component, the route renders nothing, and
  only a name no import reaches is looked up by name: a declaration of the
  routes file (vue-vben-admin's `const AuthPageLayout = () => import(…)`
  layout, which colby leaves unresolved), else a component. A relative
  specifier is the file it names. colby writes the bare identifier and takes the module's first
  component, else its first function whose name starts with a capital,
  whatever the import names, and otherwise any component of the
  identifier's name, which the Vue resolver and name matching bind too:
  vue-vben-admin's `component: IFrameView`, imported from a layouts module
  of three lazy constants, renders `BasicLayout` (`vue_router.rs`).
- **Angular `children` and nested constants written elsewhere (W7-13).**
  A route's `children` are read only from an array written in place, and a
  path constant's nested object only from an object written in place; colby
  takes the first `[` or `{` after the key, so `children: CHILDREN` read the
  array of a later entry, and `path: paths.account.path` whose `account`
  names another constant read the next field's object (`angular_router.rs`).
- **A cycle of Angular mounts (W7-13).** A routes file in a cycle of
  `loadChildren` mounts sits under the prefixes of its own chain up to the
  first file that repeats; colby memoizes each file's prefix in the order it
  renames the routes, so in a cycle a file's name depended on which route
  was renamed first (`angular_router.rs`).
- **An Angular path constant that aliases itself (W7-13).** A chain of local
  aliases (`const { create } = internalRoutes.accounts;`) is followed at most
  eight hops, and an alias that leads back to a chain being read reads
  nothing; colby follows aliases without a bound, so `const a = a.b;`
  recursed until the stack ran out (`angular_router.rs`).
- **A path two Angular routes of one app serve, and Angular redirects
  (W7-13).** A navigation call matches only the routes of its own app, as in
  colby, and a path two routes of that app serve stays unresolved. A
  redirect is followed through the routes and the other redirects at most
  four hops, whatever order its files are read in: a path a route serves
  keeps the route, a path whose redirects lead to two routes reaches neither,
  and so does `/` when two root `**` redirects disagree. colby keeps the
  first route of a path in node order (`addRouteTo`) and applies redirects
  in node and file order for four passes, the first to claim a path keeping
  it, so which redirect wins and how long a chain resolves depend on an
  order a sync changes (`angular_router.rs`).
- **An Angular destination (W7-13).** `'/editor/' + slug` is the literal
  and one segment only when the literal ends with `/` and one operand
  follows; a conditional or a template is read whole, as Vue Router reads
  its destinations; a relative arm of a conditional, and an arm that leaves
  the site (`//auth.example.com/login`), drop out before the arms are
  matched; `.concat` adds a segment per argument, its arguments split at
  the top level; and a route or a redirect whose path holds a constant the
  cross-file pass could not read is in no table. colby adds
  `/` and a hole to any literal head, so `'/redirect' + path` reached
  `/redirect/:x` and `'/a/' + b + '/c'` reached `/a/:x`, reads the literal
  heading a conditional or a template (a hole sharing a segment counts as
  the segment), checks only the first arm of a conditional, matches an
  absolute URL's path (`//auth.example.com/login` reached `/login`), splits
  `.concat`'s arguments at every comma, and matches an unread constant's
  placeholder as a literal segment, which any hole of a destination fits
  and a destination written the same way names (`angular_router.rs`).
- **Angular workspace markers follow a sync (W7-23c).** An app's root is
  the nearest directory above a routes file holding an `angular.json` or an
  `nx.json`, here as in colby. Here both markers, in each directory above a
  JavaScript-family file, are JavaScript control inputs, recorded
  whether or not the project uses Angular, so a sync that adds, removes or
  edits one re-resolves the JavaScript family and the routerLink edges are
  drawn again; colby's sync and watcher do not follow them, so a library's
  calls keep the apps they had until a full index (`control_inputs.rs`,
  `angular_router.rs`).
- **A path two SvelteKit pages of one app serve (W7-12).** A navigation
  call matches only the pages of its own app, as in colby, and a path two
  pages of that app serve (`(a)/x/+page.svelte` beside `(b)/x/+page.svelte`,
  or the path two `[[optional]]` pages shorten to) stays unresolved, with no
  dynamic page standing in. colby's `addRouteTo` keeps the first page of a
  path in node order, which a sync changes (`sveltekit_router.rs`).
- **A SvelteKit destination that is no whole literal, or leaves the site
  (W7-12).** `goto` and `redirect` read their destination whole, as Vue
  Router does: a string, a template whose holes fill whole segments, a
  conditional of them, or, for `goto`, a local initialized to one; and an
  absolute or protocol-relative URL reaches nothing (an arm of a conditional
  that is one drops out before the other arms are matched, so
  `sso ? 'https://auth.example.com/login' : '/login'` still reaches
  `/login`). colby reads the literal heading the expression and keeps an
  absolute URL's path:
  `redirect(303, '/article/' + slug)` is read as `/article/` and reaches an
  `/article` page, a hole sharing a segment counts as the whole segment
  (`` `/profile/@${name}` `` reaches `/profile/@:user`, as
  `` `/create/preview-02${url.search}` `` reaches `/create/:item`), and
  `redirect(303, 'https://auth.example.com/login')` reaches the app's own
  `/login` (`sveltekit_router.rs`).
- **SvelteKit's `$lib` in a monorepo (W7-12).** An import of `$lib/x` is
  the file `src/lib/x` of the importing file's app, the directory above its
  first `src`, `pages`, `app` or `routes` folder, and reaches that file's own
  node, as every import edge does; colby reads `src/lib/` at the repository
  root, which in a monorepo is no app's, and takes the first node
  `getNodesInFile` returns for the file (`svelte.rs`).
- **A Svelte store subscription (W7-12).** `$store` in a component binds the
  one variable or constant named `store` its own file declares, and nothing
  else; colby takes the first variable or constant of the name anywhere in
  node order, so `$page` from `$app/stores` reached any project `page`
  (`svelte.rs`).
- **A component's own blocks after a self-closing `<script />` (#2989,
  #3070, OD-C74).** What a Svelte instance `<script>` or a Vue `<script setup>`
  declares is the component's own, and the blocks are the `<script>`
  elements the extractors read, in any case: a self-closing
  `<script src=… />` opens none. colby's `isSfcPrivate` reads lines, and
  opens a block at such a tag that runs to the next `</script>`, so the
  `<script setup>` after a `<script src="./legacy.js" />`, which the
  extractors read on their own since `61776927` and `de0a4eb3`, would be a
  plain, exportable script whose functions another file reaches by name,
  and a Svelte `<script module>` after a self-closing head script would be
  private. The same element reading opens a block whose opening tag spans
  several lines (`<script\n  lang="ts"\n>`) and a `<script>` that follows
  `</script>` on the same line; colby's line reader opens neither, so it
  judges their declarations private, while here a plain or module script
  written that way stays exportable (`sfc_scripts.rs`).
- **A component name with several definitions in one folder (W7-12,
  #3020).** The React, Vue, Astro and Svelte component resolvers bind the
  one definition of the name in the referencing file's folder or a folder
  below it, the folder compared whole, else (React) the one in a component
  folder, else the one of the project. Several in one of these tiers link
  none, whichever the index lists first: a name a file uses goes on to name
  matching, and a React Router route's layout, which no name match follows,
  stays unresolved (a layout the route file declares itself binds before the
  tiers, next entry); colby takes the first of the folder's, and of React's
  component folders (`component_folder.rs`, `react.rs`, `vue.rs`,
  `astro.rs`, `svelte.rs`).
- **The layout a React Router route file declares itself (W7-12).** A
  route's layout the route file does not import is, after a module-level
  value of the name, the function, class or component the route file
  declares at its top level, the first by position, as the file's tags take
  it; a name the file declares only as something else (a type alias, an
  enum) is no other file's component, and only a name it does not declare
  goes to the component tiers. colby's `layoutComponent` hands such a name
  to `resolveComponent`, whose folder tier takes the first definition the
  index lists, so a route file's own `Shell` lost to a `Shell` in
  `src/components/` that the index listed first (`react.rs`).
- **A tag imported from a module that exports no component under its name
  (W7-09e).** A JSX tag imported from a module of the project renders what
  the module exports under the name, as colby's (#2563); when the module
  exports no component there, the tag keeps the edge import resolution
  gives it, where colby's `jsx-render` pass draws nothing for the tag. The
  resolver chain has no way for one resolver to veto the next, and the
  static `references` edge is import resolution's (`react.rs`).
- **A framework name pattern with two candidates (W7-19a).** Express's
  middleware, controller and service patterns and Astro's component names
  resolve only through their one candidate: two declarations of a middleware
  name in the reference's file, two methods whose paths name the controller or
  the service, or two components of the name in the file's folder answer
  nothing, and the reference goes on to import and name resolution as if the
  framework were not detected. colby takes the first in its store's order, so
  its edge follows the order the files were indexed in (`express.rs`,
  `astro.rs`).
- **Express middleware without its suffix (W7-19a).** colby's middleware
  resolution falls back to the name without a `Middleware` suffix when no
  declaration carries the whole name. The port does not: a whole name passes
  the prefilter only when a node that declares nothing carries it (an import,
  a parameter), and with the same-file rule the fallback then links that
  import's call, `corsMiddleware()` from `cors-kit`, to the file's own `cors`,
  which it is not. The outcome also reads whether another file declares the
  whole name, which a sync cannot re-read from an edge to `cors`
  (`express.rs`).
- **An Express controller's object (W7-19a).** colby's controller resolution
  also takes a method of the name from the files of nodes named
  `XController`. The port does not: with the same-file rule that finds only
  the method of an `XController` object the reference's own file declares,
  which the instance-method strategy links already, and its outcome reads
  which files declare `XController`, which a sync cannot re-read from the
  edge to the method (`express.rs`).
- **The `Astro` global (W7-19a).** Astro claims `Astro` and every name that
  starts with `Astro.`, so `Astro.redirect(…)` and `Astro.cookies.has(…)`
  resolve to their own source (1.0) whether or not any file declares
  `redirect` or `has`. colby's prefilter lets such a call through only when
  one of its names is declared somewhere, so there it resolves or stays
  unresolved by what unrelated files declare (`astro.rs`).
- **A name heuristic's tier with two candidates (W7-19b).** The pick the
  Django, Flask, FastAPI, Spring, ASP.NET, SwiftUI, UIKit, Vapor, Rust and Go name heuristics share (#2225) resolves a tier only
  through its one candidate: two declarations of the name in the reference's
  file, its directory, a preferred folder or the project answer nothing and
  stop the search, and the reference goes on to import and name resolution
  as if the framework were not detected. colby takes the first in its store's
  order (`frameworks/name_heuristic.rs`). Go's conventions search only the
  reference's file and package, and stop at a pick that answers nothing, as
  Spring's and ASP.NET's do; colby tries the next convention only when there
  is no candidate either. In a package of valid Go the stop changes no
  result: the package declares no type and function of one name, and its
  build-tag twins share their kind, so a later convention could only answer
  nothing again or find no candidate (`frameworks/go.rs`).
- **A name heuristic's pick in another code family (W7-19b).** A pick written
  in another code family than the reference answers nothing, for a `calls`
  reference too: a Python `get_db()` in a FastAPI project whose one candidate
  is a TypeScript `get_db` is left to the other strategies. colby passes a
  framework's `calls` result across families, as a React Native or Expo
  bridge call needs, so there the guess links it; for every other kind its
  gate drops the pick and both answer nothing. A candidate of another family
  still holds its tier (`frameworks/name_heuristic.rs`).
- **A name a Python file imports (W7-19b).** The Django, Flask and FastAPI
  name heuristics guess no name the reference's file imports: the import
  names the module or the package that declares it, and import resolution
  answers there, as for a React component (#2120). netbox draws with
  `svgwrite`'s `Group`, which colby's Django resolver links to netbox's own
  `Group` model by its capitalized name; here the call resolves as it would
  without Django (`frameworks/python.rs`).
- **No name match reaches a route (W7-19b).** A route is named by the URL it
  serves, which no reference spells as a name, so the name matcher offers no
  route. A Django URL can read like one: in DRF's tests a route served at
  `path` took the imports and calls of Django's own `path`, and
  `path('not_found', not_found)` resolved its handler to the route itself,
  which now reaches the function. colby's exact-name match passes a route, an
  importable kind there, and draws those edges (`name_matcher.rs`).
- **A Spring binding's key is Spring's alone (W7-19c).** The reference an
  `@Value` or `@ConfigurationProperties` binding makes resolves only through
  the Spring resolver: one key spelt alike binds at `0.9` and of several the
  base file's (else the shortest file name's) at `0.75`; a key no config file
  holds stays unresolved, and so does one without a dot, which Spring's #1180
  gate passes over. colby lets import and name resolution outrank Spring's
  `0.75`, against its own comment that the base `application.yml` wins over
  the profile variants: a key two files hold binds, when spelt exactly, to the
  qualified-name match's first (`application-dev.yml` before
  `application.yml`), and when spelt loosely, like a key no file holds, to the
  binding node itself, which is named as its key (`frameworks/spring.rs`,
  `resolver.rs`).
- **Spring config keys of equal rank (W7-19c).** Of the keys a binding names
  that rank alike (base files, profile files with names of one length, or
  keys of the shortest length under an `@ConfigurationProperties` prefix),
  the one whose file shares the most directories with the binding's wins,
  then the first by file, line, column and id: the modules of a multi-module
  project each hold an `application.yml` and read their own (in mall, five
  `mall-portal` bindings link to `mall-portal`'s keys, not `mall-admin`'s).
  colby takes the first in its store's order, which its comment calls the
  path's (`frameworks/spring.rs`).
- **Spring's conventions stop at a pick that answers nothing (W7-19c).**
  Spring's convention rules (`…Service`, `…Repository`, `…Controller`, one
  capitalized word, `…Component` or `…Config`) go on to the next rule only
  when a rule finds no candidate. A rule whose shared pick answers nothing (a
  tier of two, a pick in another code family) ends them, so a later rule does
  not guess again with other kinds and folders. colby tries the next rule only
  when there is no candidate either, and takes the first otherwise
  (`frameworks/spring.rs`).
- **Play's nearest controller (W7-19c).** Of the classes named as a routes
  line's controller, Play takes the one whose file shares the most directories
  with the routes file, and answers nothing when two share as many, or when
  the action it picks is in another code family than the reference. colby
  takes the first class in its store's order whose file has the action (since
  `4c572e07`, the first class or object whose own member is the action; v1.6.4
  audit row 59): in play-samples, whose projects each hold a `HomeController`,
  that links most projects' routes to one project's controller
  (`frameworks/play.rs`).
- **Play reads only routes lines (W7-19c).** Play resolves a reference only
  when a routes file makes it, and such a reference takes no other strategy's
  answer: a line Play answers nothing for stays unresolved. colby also guesses
  a `Controller.action` that Scala or Java code writes, and lets name matching
  guess a line it leaves: in play-samples that links two Scala calls of
  `play-scala-websocket-example` to Java methods of
  `play-java-websocket-example`, and `play-scala-tls-example`'s `GET /`, whose
  three nearest `HomeController`s tie, to `play-scala-anorm-example`'s
  (`frameworks/play.rs`, `resolver.rs`). Since `4c572e07` colby's guess in code
  takes the caller's language first, then the caller's own file and the
  overload the arguments fit, so the Scala-to-Java example predates it; colby
  still claims a `Controller.action` in code (v1.6.4 audit row 59).
- **Laravel and Drupal take one candidate (W7-19d).** Where colby takes the
  first of several candidates in its store's order, Laravel and Drupal take
  the only one and answer nothing for several: a `Controller@action`'s
  method among the files of the controller classes so named (those whose
  file ends with a written namespace path first), a resource route's
  controller among the classes whose file ends with its path (akaunting's
  `Common\Companies` is both `Common/Companies.php` and
  `Api/Common/Companies.php`, and its two routes files mean one each), a
  Drupal routing file's bare namespaced class, and a `hook_X`'s
  implementation. Of several Drupal controller classes of a handler's name,
  Drupal takes the only one whose file holds the method, where colby takes
  its first class and, when that file lacks the method, the class itself
  (`frameworks/laravel.rs`, `frameworks/drupal.rs`).
- **Laravel and Drupal candidates are PHP's (W7-19d).** Laravel's
  controller classes, Drupal's handler classes and its hook
  implementations are PHP classes and functions; colby takes them in any
  language, a Pascal `.inc` file's functions among the hook
  implementations (`frameworks/laravel.rs`, `frameworks/drupal.rs`).
- **Laravel's and Drupal's claims read the reference (W7-19d).** colby's
  claims take `Controller@action`, namespaced class names, `Class::method`
  and `hook_X` past the name prefilter wherever they are written, so every
  PHP `use Foo\Bar;` reaches its resolvers, and Drupal's namespaced-class
  rule links it at `0.85` to any project class `Bar`, in any namespace,
  which no sync then revisits when such a class comes or goes (since
  `a2870563` the rule asks the named namespace first and keeps that fallback;
  v1.6.4 audit row 162). Laravel claims only a Laravel route's references,
  Drupal only a routing file's and the `hook_X` names, and Drupal's handler
  rules answer only a routing file's references; a `use` import stays import
  resolution's (`frameworks/laravel.rs`, `frameworks/drupal.rs`,
  `resolver.rs`).
- **A Drupal routing handler is Drupal's alone (W7-19d).** A routing file's
  reference takes no other strategy's answer, so a handler Drupal answers
  nothing for stays unresolved. colby lets the other strategies answer it:
  without this rule instance-method matching linked four of drupal/drupal's
  `_entity_form: <entity type>.<operation>` routes to an entity class's
  method named for the operation (`menu.delete` to `Menu::delete()`, and
  `filter_format.disable`, `image_style.flush`, `entity_form_mode.delete`
  alike), where the route serves the entity type's form handler
  (`frameworks/drupal.rs`, `resolver.rs`).
- **Rails takes one candidate (W7-19e).** Where colby takes the first of
  several candidates in its store's order, Rails takes the only one and
  answers nothing for several: a route's action among the files of the
  controller classes so named (after the filter by the controller's module
  path), a model among the classes of its name in a path holding
  `app/models/`, and a controller among those in a path holding
  `controllers/` (`frameworks/rails.rs`).
- **Rails candidates are Ruby's (W7-19e).** A route's action and Rails'
  controller, model, helper, service and job candidates are Ruby methods,
  functions, classes and modules; colby takes them in any language, a
  monorepo front end's TypeScript `UsersController` among a route's
  controllers (`frameworks/rails.rs`).
- **ASP.NET's conventions stop at a pick that answers nothing (W7-19f).**
  ASP.NET's convention rules (`…Controller`, `…Service` or `I…`,
  `…Repository`, a letters-only model, `…ViewModel` or `…Dto`) go on to the
  next rule only when a rule finds no candidate. A rule whose shared pick
  answers nothing (a tier of two, a pick in another code family) ends them,
  as Spring's do. colby tries the next rule only when there is no candidate
  either, and takes the first otherwise (`frameworks/aspnet.rs`).
- **An ASP.NET constant route takes one value (W7-19f).** A FastEndpoints
  route whose path is a constant (`Post(CreateContributorRequest.Route)`) is
  renamed by its value only when every C# class or struct of the constant's
  class name that declares the field gives the same value; several values
  leave it the name its file gives it. colby takes the first such class in
  its store's order (`frameworks/aspnet.rs`).
- **An ASP.NET route takes a base's template only from the one class of its
  name (#3389).** A controller with no `[Route]` of its own takes the
  templates of the nearest base class that declares any; one declared in
  another file is followed from file to file, five files at most, and each
  base on the way is read only when exactly one C# class has its name
  (partial declarations count as several). A name several classes share, or
  a chain that reaches no template, leaves the route the name its own file
  gives it, and a sync gives that name back when the base goes. colby takes
  the first class of the name that gives a template, in its store's order,
  and its sync keeps the last name. Such a route is named without the
  controller's `[Area]` until its base is read, as colby names it once the
  base is read; colby's extraction keeps the area, so only an action
  template that itself writes `[area]` under a base colby never finds reads
  differently (`frameworks/aspnet.rs`, `frameworks/aspnet_routes.rs`).
- **An ASP.NET base `[Route]` that is no literal names no route in its own
  file but leaves a controller in another file its own name (#3389, as
  colby).** A controller with no `[Route]` of its own whose nearest base
  declares templates, none of them a string literal (`[Route(Routes.Api)]`),
  gives no route when that base is in the controller's file, as a template
  that is no literal gives none. When the base is in another file, the
  controller's routes keep the names their own file gives them (`POST /`,
  `GET /{id}`): extracting the controller's file cannot read the base, and
  post-extraction renames a route but cannot remove one
  (`ReferenceResolver::run_post_extract` upserts the nodes `post_extract`
  returns). colby reads both cases the same way, and the reading before
  #3389 read no base's template. A sync ends where a fresh index does both
  ways: the base's template coming to name no literal, and naming one again
  (sync cases `csharp_aspnet_base_route_template_is_no_literal` and
  `csharp_aspnet_base_route_template_is_a_literal_again`). Leaving no route
  across files too needs a way for post-extraction to remove a route, or a
  pass that owns inherited routes (`frameworks/aspnet.rs`,
  `frameworks/aspnet_routes.rs`).
- **An ASP.NET named template is read only as a string literal (#3389).**
  `[HttpGet(template: Routes.List)]` and
  `[AcceptVerbs("GET", Route = Routes.List)]` give no route, as
  `[HttpGet(Routes.List)]` gives none in both. colby reads a named argument
  that is no literal as its text written and names the route
  `GET /api/Users/Routes.List` (`frameworks/aspnet_routes.rs`).
- **An ASP.NET `[controller]` reads the controller's own `[ControllerName]`
  and drops its suffix in any case (#3389).** ASP.NET Core replaces
  `[controller]` by `ControllerModel.ControllerName`, which
  `DefaultApplicationModelProvider` sets from the class name less a
  `Controller` suffix matched `OrdinalIgnoreCase` (dotnet/aspnetcore
  `0c4e0217`, `src/Mvc/Mvc.Core/src/ApplicationModels/DefaultApplicationModelProvider.cs`),
  and which only a convention or a model provider changes. ASP.NET Core
  ships no `[ControllerName]`; Asp.Versioning's (dotnet/aspnet-api-versioning
  `1a22bb42`, `ControllerNameAttribute.cs`, `ApiVersioningApplicationModelProvider.cs`)
  sets the name from its value and is not inherited
  (`AttributeUsage(Inherited = false)`). So a class's own
  `[ControllerName("people")]` names `[controller]` `people`, a base's names
  no subclass, one that is no literal gives no route whose template reads
  `[controller]` (under a template that comes from a base in another file,
  none but a route whose action template stands alone), and
  `Lowercontroller` reads `Lower`. colby reads
  the class name less a case-sensitive `Controller` and no
  `[ControllerName]`. Not read: Asp.Versioning applies the name only to the
  controllers its filter selects (`[ApiController]`, possibly on a base or
  the assembly) and its default convention trims trailing digits from the
  other names; a convention attribute of the project's own may pass to
  subclasses (`frameworks/aspnet_routes.rs`).
- **An ASP.NET static, abstract or generic method is no action (#3389).**
  ASP.NET Core's `DefaultApplicationModelProvider.IsAction` (same file) takes
  no static, abstract or generic method, so
  `[HttpGet] public static IActionResult X()`,
  `[HttpGet] public abstract IActionResult X()` and
  `[HttpGet] public IActionResult X<T>()` give no route. colby takes any
  public method (`frameworks/aspnet_routes.rs`).
- **An ASP.NET abstract or generic class is no controller (#3389).** ASP.NET
  Core's `ControllerFeatureProvider.IsController` (dotnet/aspnetcore
  `0c4e0217`, `src/Mvc/Mvc.Core/src/Controllers/ControllerFeatureProvider.cs`)
  makes no controller of an abstract class or an open generic one: the
  controllers deriving from it serve its actions, each under its own name.
  So an action whose innermost class says `abstract` or writes type
  parameters (`CrudController<T>`) gives no route whose template reads
  `[controller]`, as under a `[ControllerName]` that is no literal (under a
  template that comes from a base in another file, none but a route whose
  action template stands alone), and keeps one that reads none
  (`[HttpGet("~/crud/ping")]`, a class `[Route("api/fixed")]`). Not read, so
  no route (fail closed): the routes each deriving controller serves for
  the base class's actions under its own name (`GET /api/Items` for
  `ItemsController : CrudController<Item>`), and the verb attributes an
  override takes from the method it overrides (`HttpMethodAttribute` is
  `Inherited = true`, and `DefaultApplicationModelProvider` reads a
  method's attributes with `GetCustomAttributes(inherit: true)`), since a
  route is read only from the attributes written on its action. An
  `abstract` written only on another part of a partial class is not read
  either, so the routes of the part that does not write it are named as a
  controller's. colby names such a route by the abstract or generic class's
  own name (`GET /api/Crud`), and the reading before #3389 kept
  `[controller]` as written (`frameworks/aspnet_routes.rs`).
- **An ASP.NET inherited route's parts are read back as written (#3389).** A
  route whose template comes from a base in another file keeps its
  controller name, action and verb in its qualified name; post-extraction
  reads each back as anything but a `:` or a line terminator, so
  `[ActionName("get-items")]`, `[ControllerName("audio-files")]` and an
  `M-SEARCH` verb are named by the base's template, and a part holding a
  `:` or a line terminator gives no route. colby reads the controller and
  action back only as identifiers and the verb only as capitals, and leaves
  any other such route the name its own file gives it
  (`frameworks/aspnet.rs`, `frameworks/aspnet_routes.rs`).
- **SwiftUI's, UIKit's and Vapor's conventions stop at a pick that answers
  nothing (W7-19g).** Their convention rules (SwiftUI's `…View`, `…ViewModel`,
  `…Store` or `…Manager` and model; UIKit's `…ViewController`, `…View`,
  `…Cell` and `…Delegate` or `…DataSource`; Vapor's `…Controller`, Fluent
  model and `…Middleware`) go on to the next rule only when a rule finds no
  candidate. A rule whose shared pick answers nothing (a tier of two, such as
  a type and its `extension` in one folder, or a pick in another code family)
  ends them, as Spring's and ASP.NET's do. colby tries the next rule only when
  there is no candidate either, and takes the first otherwise; where that is
  an `extension`, its Swift type gate moves the edge to the declaration the
  extension extends, as Rust's name matching does after the framework
  answers nothing, so the target is mostly the same and only the resolver and
  the confidence differ (`frameworks/swift.rs`).
- **A Vapor handler's overloads (W7-19g).** Of one type's methods named as a
  route's handler (`use: index`), the one a route takes when there are
  several is the sole one whose first lines (at most three, not past its end)
  declare a `Request` parameter (`(req: Request`, `(_ req: Request`); none or
  two such leave the handler unresolved. colby takes the earliest of those
  that declare one, else the earliest of all, which guesses when both or
  neither take the request Vapor passes (`frameworks/swift.rs`).
- **Rust's conventions stop at a pick that answers nothing (W7-19h).** Rust's
  convention rules (`…_handler` or `handle_…`, `…Service` or `…Repository`, a
  letters-only capitalized model) go on to the next rule only when a rule
  finds no candidate the reference can name under the Rust scope rule. A rule
  whose shared pick answers nothing (a tier of two, a pick in another code
  family) ends them, the module rule's too, as Spring's do. colby tries the
  next rule only when there is no candidate either, and takes the first
  otherwise (`frameworks/rust.rs`).
- **A Rust module is its file node (W7-19h).** The module rule links a
  lowercase name to the file node of the root's `src/<name>.rs` or
  `src/<name>/mod.rs`, or of a workspace crate's `src/lib.rs` or
  `src/main.rs`. colby takes that file's module node, which no Rust
  extraction writes, else the file's first node by line and id, which is a
  declaration rather than the file when one written on the file's first line
  (a `const`, an `enum`, a field) has an id sorting before `file:`
  (`frameworks/rust.rs`).
- **A Cargo workspace's crates (W7-19h).** The crates the Rust module rule reads
  come from members inside the project: a member that is an absolute path or
  leaves the root once normalized, and a glob whose static prefix does, is
  neither read nor listed. colby read such a member's manifest and then found no
  indexed crate root there; since `7021de5c` (#3025) it refuses them too, so
  this part is no longer a difference (v1.6.4 audit row 116). A glob member's
  walk lists each directory's subdirectories sorted by name, where colby's come
  in the filesystem's order. A name two members give (both their names, or one's
  name and the other's `_` alias) names neither, where colby's later member
  takes it; Cargo itself refuses two packages of one name. A glob reads `*`,
  `?`, `[…]` (`[!…]` and `[^…]` negated), `{a,b}` and `**`, the part of
  picomatch a Cargo workspace writes; any other form (a leading `!`, an extglob,
  a group, an escape, a POSIX class, a brace without a comma) expands to nothing
  (`frameworks/cargo_workspace.rs`).
- **The crates a Rust `use` path reaches (#2692, #3014).** The crate graph a
  `use` path and a module path walk is every `Cargo.toml` at or above an
  indexed `.rs` file, the same manifests that tell the project's crates from
  outside ones, each with the project crates its dependencies name by `path`,
  by the workspace's `[workspace.dependencies]` or by package name. colby's
  graph is the root package, the workspace's members and the path dependencies
  they name. A path dependency that leaves the root is an outside crate here,
  its manifest unread, where colby falls back to a project crate of that
  package name; a manifest's package name is read on its `name =` line in the
  `[package]` section, and an array table (`[[bin]]`) ends a dependency table
  (`rust_modules.rs`).
- **Two Rust globs bringing in one name (#2714).** Where two globs of a file
  bring in items of one name from different files, the bare name links neither:
  Rust refuses the ambiguity. colby keeps both in scope and lets name matching
  pick one (`rust_modules.rs`, `rust_scope.rs`).
- **A Rust `use` in another function's block (#3014).** Where no `use` binds a
  bare name where it is written, colby's `rustUseItemsAt` falls back to every
  `use` of the file, so one in a function's body binds the name in a sibling
  function too. Here the fallback reads the module-level `use`s alone (a
  block's `use` binds nothing outside its block), and where only a block's
  `use` binds the name, the name is what the file's globs bring in, no other
  file's item when the file has no glob (`rust_modules.rs`).
- **A Rust `use` tree of any length (#3014).** colby's `use` pattern reads a
  tree of at most 2,000 bytes, so a longer one (a re-export listing a hundred
  names) binds nothing, and a module path through its module finds no item of
  the names it lists. Here a tree is read to its `;` however long it is. A
  `use` whose `;` never comes, or whose braces don't pair before it, leaves its
  file's modules unread, so a name a `use` binds through them, a path and a
  glob into them link nothing (`rust_modules.rs`, next entry).
- **A Rust module that can't be told (#3014, #2714).** colby reads a module
  whose braces don't close, or one of whose `use`s can't be read, as a walk it
  can't follow, and falls back: a module path into it (`sync::x()` in
  `src/a.rs`, walking to `src/a/sync.rs`) is read again as a 2015 path from
  the crate's root (`src/sync.rs`'s `x`), a name a `use` binds through it
  (`use crate::a::sync::x;`) is left to name matching (`rustUseItemsAt` gives
  no ids), which reaches the same `x`, and a bare name a glob over it would
  bring in goes to an item of another module the glob's last segment names
  (`rustGlobCovers`, `src/other/sync.rs`'s `helper`). Here a walk that reaches
  such a module, directly or through a module's `use`s and globs, ends with
  nothing, as through a module that holds no such item, so no fallback links a
  name the module never held while its braces close: a sync after the braces
  stop or start closing touches no name that reaches those references, and
  would keep what a fresh index drops. The fallbacks stay only where the walk
  leaves the project or can't be followed (next entry; `rust_modules.rs`,
  `rust_scope.rs`).
- **A Rust walk into a module the project does not hold (#3014, #2714).**
  colby's walk gives no module where a step names one the project does not
  hold (`rustSubmodule` and `rustWalkModules` return `null`, name-matcher.ts
  11684 and 11782 at `461a5d87`), and a lookup through it falls back as
  through a module that can't be told: `rustUsePathItems` answers `null`
  (11928, 11930), so `rustPathsItems` and `rustUseItemsAt` give no ids and
  name matching picks the name; `rustGlobbedItems` counts a glob of such a
  module as unknown (11895), so `rustGlobScope` goes to `rustGlobCovers`
  (12068); and `rustPathTarget` reads the path again as a 2015 path from the
  crate's root (12516). Here a step names nothing when its module holds no
  module of that name (inline, or a file `name.rs` or `name/mod.rs`; in the
  root of a binary, a test, an example, a bench, a build script or
  `src/main.rs`, only a file the root declares by a `mod` line), binds none
  by a `use` of its own level, and no glob of its own level brings one in,
  and no crate has the name; a lookup through it finds nothing, as through
  an empty module. colby's `rustSubmodule` reads every module by its file
  alone (11684), so `use app::enc::compress;` in `src/bin/other.rs` walks
  into `src/bin/app.rs`, another binary's root, and finds no `enc`; here
  such a root's undeclared neighbour is no module of it, and the head falls
  through to the crate names, where the package's own name is its library.
  A library's modules are read by their files, as colby reads them. A glob of the step's module brings in the modules it may see
  there (next entry). `use crate::sync::LIMIT;` with no `src/sync.rs`
  shadows the file's own `LIMIT` and links nothing, a glob of a `sync` the
  project does not hold brings nothing in, and `util::take()` under `use
  crate::sync::util;` is no 2015 path to the root's `util`. So an empty
  module file that comes or goes, a glob of a missing module that comes or
  goes, and a module with such a glob that stops or starts closing its
  braces change no answer for a name the module does not hold, which a sync
  does not touch. The fallbacks stay where the walk leaves the project or
  can't be followed: a path's head that the module the path is written in
  takes by its own `use` from the standard library or an outside crate, or
  that only its own glob of an outside crate may bring in (past the head,
  and through another module's glob, such a name is no module of the
  project, two entries below), a bare name a `use` or a glob binds through
  a module a `#[path]` attribute names (the `use`'s own import and a module
  path through it link nothing, three entries below), two
  modules of one name that two globs bring in, a `crate::` with no single root (in a 2015 crate, the root a bare `use`
  path starts from too), a `super::` above one, and a walk deeper than eight
  steps. A file under no manifest knows no outside crate, so there a path
  from one (`use mio::Registry;` in a copy of tokio's `src/` alone) names
  nothing too, and its name stays unresolved rather than matched to the
  project's own `Registry` (`rust_modules.rs`).
- **A Rust module a glob brings in (#3334).** As colby's
  `rustGlobbedSubmodule` (name-matcher.ts at `1ddbe699`) does for a path's
  head, a step looks a module up through the globs of the module it is
  looked up in, after that module's own `mod`s and named `use`s: a glob of
  a module it is written inside (`use super::*;`) sees every module that
  one declares or passes on, a glob of any other only what reaches the
  module the glob is written in, as Rust's visibility does: the modules it
  declares, the items it holds and the names its `use`s and globs pass on,
  in turn, where they are `pub`, `pub(crate)` in the same crate,
  `pub(super)` with the glob inside the module around them, or `pub(in
  path)` with the glob inside the module the path names (`pub(self)` and no
  `pub` reach no further than their module); from outside, a module whose
  declaration doesn't reach is none and a file is a module only where the
  module declares it so. colby reads globs for a path's
  head alone; here a step past the head reads a glob of its module with a
  `pub` of any form (`pub(self)` too) as well, and one with none for a path
  written inside that module, as the entry on a module's private imports
  says (`crate::net::gzip::write()` through net's `pub use
  crate::store::*;`). colby walks a glob's own path without globs; here
  that walk reads them as any step does, and the steps under way end a
  cycle. Beside a glob that reaches an outside crate, a module a glob of
  the project brings in is the step's, as colby's skip of the outside glob
  gives (Rust compiles a path through the name only where the outside glob
  brings in none of it); where none does, the name is one only an outside
  crate may fill (next entry). A glob that can't be followed leaves the step
  unfollowed, and two globs that bring in two modules of one name leave it
  unfollowed, where colby takes the first (`rust_modules.rs`).
- **A Rust lookup through a module only an outside crate may fill (#3014,
  #3334).** colby skips a glob that reaches an outside crate when it looks
  a module up through globs (`rustGlobbedSubmodule`, name-matcher.ts 11716
  at `461a5d87`), and a `use` whose walk leaves the project when it looks a
  step up (`rustSubmodule`, 11682; a step past a path's head reads no glob,
  11783), and a walk that then finds no module is unknown: a glob of it
  counts as unknown (`rustGlobbedItems`, 11895-11899), a `use` path through
  it gives null (`rustUsePathItems`, 11926-11930; `rustPathsItems`, 11967),
  so `rustUseItemsAt` gives no ids and name matching picks the name (12216,
  12225). So `use self::b::b::x;` in `src/lib.rs`, through `pub mod b {
  pub use b::*; pub(crate) use futures::*; }` of `src/b.rs`, links the
  root's `fn x`, as `use crate::m::q::x;` does where `src/m.rs` holds no `q`
  and writes `pub(crate) use futures::*;` or `use std::q;`, as `use
  super::q::x;` in `src/m/sub.rs` does there, as `use q::x;` does in a
  module that globs `src/m.rs` or binds `use crate::m::q;`, and as `use
  helper::run;` does in `src/a.rs` under `use super::*;` where the root
  writes `use futures::*;` and the project holds no `helper`. Here a name a
  module holds only from the standard library or an outside crate (a name
  a `use` takes from outside the project, `io` of `io::*` beside `use
  std::io;` included, or a name nothing of the project brings in and an
  outside crate's glob may) is no module of the project at a step past a
  path's head, wherever the path is written, and where a glob of another
  module would bring it in; and for a lookup through a module from outside
  it (a path or a glob written outside the module, and in turn the modules
  that lookup goes through), a `use` or a glob of the module whose path
  leaves the project by such a step brings in no item of the project, as
  one that names an outside crate brings in none. Every link above is
  none, with the outside glob or the `use` and without it, so its coming
  or going changes no answer in another file. The fallback stays only for
  a path's head that the module it is written in binds so by its own `use`
  or glob (`use futures::q;`, `use std::io;`, `use futures::*;`), for a path
  whose head names an outside crate, and for a bare name the module's own
  globs would bring in (the files below the module re-resolve whole when
  such a glob comes or goes) (`rust_modules.rs`). A named `use` whose walk
  finds no module of the project binds none, so the module's globs count
  for its name: where `src/m.rs` writes `pub use crate::k::q;`, `src/k.rs`
  holds no `q` and only an outside crate (`pub use futures::*;`) or std may
  fill it, and `src/m.rs` also writes `pub use crate::c::*;`, `use
  crate::m::q::x;` links `c::q`'s `x`, as 76bca39a does. Where the outside
  crate does export a module `q`, that edge is wrong: Rust binds the named
  `use` ahead of the glob, so `crate::m::q` is the outside crate's.
- **A Rust module's private imports (OD-C120).** A path, a `use` or a glob
  written outside a Rust module reads only the module's `use`s and globs
  that write a `pub` of any form (`pub(crate)`, `pub(super)`, `pub(in
  path)`, `pub(self)` too: the restricted ones are read as far as `pub`
  reaches, wider than Rust lets them); a `use`, a rename, a group `use` or a
  glob with none is read only by one written in the module or a module
  inside it, as Rust keeps a private import there. So `crate::m::x()`,
  `crate::m::zz::w()` and `use crate::m::x as mx;` outside `src/m.rs`
  reach nothing through its `use crate::a::x;`, `use crate::a::zz;` or `use
  crate::a::*;`, where colby links `a`'s items. colby reads them from
  anywhere but through a glob: in `src/resolution/name-matcher.ts` at
  `v1.6.4` (`461a5d87`), `rustModuleItems` (line 11820) skips a `use` or a
  glob with no `pub` only for `publicOnly`, a glob's view from outside the
  module (`rustGlobbedItems`, line 11882), so the last segment of a `use`
  path or a module path (`rustUsePathItems`, line 11922) reads the module's
  private `use`s and globs, and `rustSubmodule` (line 11656), which a step
  past a path's head calls without `publicOnly` (`rustWalkModules`, line
  11760), reads its private named `use`s; upstream `main` at `73c6cff6`
  reads them the same (lines 11870, 11706). Its `pub` is any `pub` written,
  `pub(self)` too (line 11069), as the port's is. The bare-name fallback
  over a file's own `use`s and globs, of any of its inline modules, reads
  them as colby does (`rust_modules.rs`).
- **A Rust walk through a `#[path]` module that a glob elsewhere reaches
  (known gap, unreleased).** A walk that reaches a module whose file a
  `#[path]` attribute or a `cfg_attr` path sets can't be followed, whether
  it reaches the module directly (`use crate::process::reap;` beside
  `pub(crate) use self::imp::*;`, `crate::process::imp::reap()`) or through
  a glob or a `use` of another module (`pub(crate) mod unix {
  pub(crate) use super::imp::*; }` over `#[path = "unix/mod.rs"] mod
  imp;`). A bare name a `use` or a glob binds through it (`reap()` under
  `use crate::process::unix::reap;` or `use crate::process::unix::*;`)
  falls back to name matching; the `use`'s own `imports` edge and a module
  path through it (`crate::process::unix::reap()`, `unix::reap()` under
  `use crate::process::unix;`) link nothing. 76bca39a linked the import
  and the module path through such an inline module's glob, a real edge
  in tokio among them: `use
  crate::process::unix::GlobalOrphanQueue;` in `runtime/process.rs:5`
  (`process/mod.rs` holds `pub(crate) mod unix { pub(crate) use
  super::imp::*; }`) no longer imports `process/unix/mod.rs`'s
  `GlobalOrphanQueue`. B-RS2 restores that edge, and must before B's
  release. When such an attribute comes or goes, a sync
  re-resolves every Rust file. When the edit is elsewhere (a `use`, a glob
  or a cut `use` in another module, or a module file there that comes or
  goes, whose walk reaches such a module, so one state's answer is the
  fallback and the other's the walk's), a sync re-resolves only what the
  names it touches reach, and can keep the other state's answer. The four `sync_convergence` cases that pin it are
  ignored for B-RS2. This gap is only on the unreleased integration
  branch: B-RS2 closes it before B's release by porting #3064 and #3184,
  which read the file such a module names (`rust_modules.rs`,
  `codegraph-watch` `rust_modules.rs`).
- **Where a Rust `use` path starts, by its crate's edition (#3014).** colby
  reads no manifest's `edition` (name-matcher.ts at `461a5d87` reads none):
  `rustUsePathItems` walks a `use`'s path from the module the `use` is
  written in (for the name it binds, `rustPathsItems` and `rustUseItemsAt`;
  for a module it passes on, `rustSubmodule`; for a glob,
  `rustGlobbedItems`), and `rustPathTarget` alone, for any path, a `use`'s
  or not, in every edition, reads the path again from the crate's root as a
  2015 path when that walk finds no module (12513–12518), unless the module
  declares the head with a `#[path]`. Here the manifest decides, as Rust
  does: in a 2015 crate (its `[package]` writes no `edition`, or `"2015"`, or
  inherits `"2015"` from its workspace root's `[workspace.package]` through
  `edition.workspace = true`) every bare `use` path, a binding's, a block's,
  a glob's, a re-export's and the `use`'s own import, starts from the crate's
  root; from 2018 on, for an `edition` no release names, for one inherited
  from a root that writes none, and in a tree no manifest covers, it starts
  from its module and nowhere else; a path outside a `use` starts from its
  module in every edition; `crate::`, `self::`, `super::` and the standard
  library's roots read as before, and a head that names an outside crate is
  that crate's from the root too. So `use util::helper;` in `src/other.rs`
  of a 2015 crate is the root's `util` though `other` declares one (colby
  takes `other`'s), and in a 2021 crate whose `other` declares none it links
  nothing (colby links the root's). A manifest's change re-resolves the
  project's Rust files (W5-06), its `edition` included (`rust_modules.rs`).
- **The bridge a name means (W7-21).** Where colby takes the first of the
  sorted candidates, the bridges answer only through the sole one and nothing
  when there are several, without trying the next: the Swift–Objective-C
  bridge's Objective-C method a Swift call's name bridges to, and the exposed
  Swift declarations of the first base name of an Objective-C selector that
  names any; the React Native bridge's export target outside the export's
  own file, an `RCT_EXTERN` class's Swift method, a JVM export's target
  outside its own file, and the native method of the preferred platform;
  Expo modules' type fallback; and the event channel's named handler. "The
  sole one" counts distinct nodes, so two entries that reach one method are
  one candidate, and a `0.6` answer names the module of that node's first
  entry. The platform preference (Objective-C, then Swift, then any) is no
  ambiguity and is colby's. colby's order of the candidates (`localeCompare`;
  `7ff2841e` changed only the React Native bridge's, which now sorts an
  `RCT_EXTERN` class's Swift methods by UTF-16 code unit, v1.6.4 audit row 65)
  plays no part (`frameworks/swift_objc.rs`, `frameworks/react_native.rs`,
  `frameworks/expo_modules.rs`, `synthesis/react_native.rs`). Two answers
  colby gives are withheld besides (OD-B28). The Swift–Objective-C and React
  Native bridges' answers below `0.9` only fill in: one gives way to any
  other candidate whose target is in the reference's own language, however
  confident, TypeScript, TSX, JavaScript and JSX counting as one language and
  Swift and Objective-C as two. colby's Strategy 1 keeps such an answer
  beside the import and name matches and takes the most confident, so its
  `0.6` guess by name beat a `0.4` or `0.5` match of the selector a message's
  own class declares, or of the function a call's own file declares; an
  answer of `0.9` or more still returns first, as colby's does
  (`resolver.rs`). And no name-matching strategy offers or counts the
  component and prop nodes an Objective-C Paper view manager, or a Java or
  Kotlin view manager, mints: colby exports them, so they took the classes
  and properties they are named for, by the exported bonus or the same-file
  one, and made those names ambiguous. A JavaScript-family spec's component
  and props stay name-match targets, and the synthesis passes read every
  component (`name_matcher.rs`, `frameworks/fabric.rs`).
- **Framework candidates on a member chain (W7-21).** colby's Strategy 1
  keeps a framework result below `0.9` as a candidate, but two early returns
  after it read none of the candidates: an untyped JavaScript member chain of
  three or more segments not starting `this.` or `window.` returns only the
  object-path or namespace-import match, and a JavaScript, TypeScript or
  Python call on a call's result (`make().run()`) only name matching. Rust's
  resolver keeps a framework candidate in both branches (`resolver.rs`), so a
  framework's low-confidence answer for such a reference can link where
  colby's never does. The React Native bridge's `0.6` answer, the first wide
  one this meets, is not given for either shape, as colby gives none; its
  `0.95` answer for `NativeModules.Mod.m()`, which colby returns before the
  gate, is (`frameworks/react_native.rs`). The other frameworks' low
  answers in the two branches stay a difference.
- **A lone survivor of the scope filters where a language has no code family
  (#211).** An exact-name match whose scope filters narrow several
  candidates to one in another language family is declined when that
  language or the reference's has no code family, as GDScript and the config
  and markup formats have none, where colby's `name-matcher.ts` at
  `461a5d87` scores the one left `0.5` (`matchByExactName`, 16107-16116).
  colby's language gate after the pipeline judges a match only between two
  code families, so it lets such a match through: a GDScript `extends Node`
  would reach a Rust `struct Node` once its same-named enum entry was
  filtered out. When both languages have a code family, Rust scores the
  survivor `0.5` as colby does and leaves it to the same gate, which drops
  it across two code families unless a bridge (cgo, `extern "C"`) vouches
  for it. The decline is exact-name matching's: fuzzy matching after it can
  still link a function, method or class survivor at `0.3`, as it could
  when the shortcut counted before the filters. Every other survivor, and a
  lone candidate the filters did not narrow to, score as colby's do
  (`name_matcher.rs`).
- **No Expo export is bridge evidence (#2032).** colby's language gate takes
  an exported Swift or Kotlin `expo-module:` node as bridge evidence for a
  web `calls` reference (`hasBridgeEvidence`, `name-matcher.ts` at
  `e8ddc4e2`, 194-200), so a JavaScript name match may cross to it:
  `ExpoHaptics.fn()` with no `requireNativeModule` binding reaches
  `…::ExpoHaptics.fn` by its qualified name at `0.85`. `has_bridge_evidence`
  has no such clause, so that match is gated out and the call stays
  unresolved unless `expo-modules-js` answers it. No corpus of the W7-21
  review holds such a call; left to the next round (OD-B29,
  `name_matcher.rs`).
- **A partial qualified-name match takes any ending (W7-21 review).** A
  dotted or `::` name that ends another node's qualified name matches it by
  that ending alone, the call site's own file first, where colby's partial
  match (`name-matcher.ts` at `e8ddc4e2`, 12024-12063) requires the ending to
  start at a scope separator (`endsAtScopeBoundary`) and prefers a candidate
  of the reference's own language family. W7-21's dotted qualified names
  (`<file>::<Module>.<member>`) are new endings of that kind; no reference in
  the W7-21 review corpora reaches the matcher with one. Left to the next
  round (OD-B29, `name_matcher.rs`). This is the resolver's match only: the
  symbol lookups of the MCP tools, explore and the CLI end a qualified query
  on a scope boundary ([qualified symbol lookups](#qualified-symbol-lookups)).
- **Dart named constructors (#2380).** A named constructor, indexed as a
  method, is reached only by a call written through its class (`Foo.value(2)`).
  A call through a value of that type (a typed parameter or local, a chain's
  last link), or through a receiver the matcher reads as the class (`foo`) or
  scores by its words (`fooValue`), calls an instance or extension member of
  that name, or nothing, where colby's member lookup and receiver guesses take
  the constructor (`dart_members.rs`, `name_matcher.rs`).
- **Dart library-private names (#2832).** A function, method, class or enum
  is private to its library when its name starts with `_`. colby reads the
  `private` its extractor sets, which for a constructor follows the name its
  grammar's `name` field holds, the class's (`_Impl.named` is private,
  `Pair._` is not); here a constructor's own name decides, so `Pair._` is
  private and `_Impl.named` is not. A call from another library to either is
  no valid Dart (`dart_libraries.rs`, `resolver.rs`). A mixin named `_…` is
  library-private here too (it is a class node), where colby's extractor
  marks every mixin `public`: without a pubspec, colby links a class's
  `implements _M` or `with _M` to another library's `_M` when that one comes
  first, and this index to its own library's.
- **Dart extension type representations (#3406).** An extension type whose
  header names its representation (`extension type const Meters.of(final
  double value)`, `Token._(…)`) has that constructor as a method of the type
  returning it, as a class's named primary constructor (`class const
  Origin.zero(…)`) has in both indexes, so `Meters.of(…)` calls `Meters::of`.
  colby's grammar gives the representation no name node and mints no method,
  so the call stays unresolved there. Both name the type `Meters`.
- **Dart constructors called with type arguments (#3406).** This grammar
  parses `BlocProvider<T>.value(…)`, `p.Box<T>.named(…)` and `T<A>.new(…)` as
  a constructor invocation wherever it is written, so none of colby's reading
  of the comparisons and split lists its grammar makes of them is needed. The
  call is recorded by its constructor's name where the type is written, the
  chain reader typing it by the type, and the type it is called through is
  no reference (as the class of a `new` or `const` call is not); colby
  records `BlocProvider.value` and references `BlocProvider`
  (`lang/dart.rs`).
- **Import candidates are indexed files (W7-27, OD-B31).** An import, an
  include or a module path takes the first of its candidates, in colby's
  order, that the files table holds; a file over the size limit, which the
  table records without nodes, still is one. colby's `fileExists` falls back
  to the disk (`resolution/index.ts` at `e8ddc4e2`, 834-860), so there a
  candidate the index does not hold can win: a file the configuration
  excludes, one in a language the index does not hold, or a directory. An
  excluded `api.ts` wins over `api/index.ts`, `util.py` over
  `util/__init__.py`, a Rust module's `util.rs` over `util/mod.rs`, a PHP
  include's path as written over its `.php` form, and a quoted C include's
  header beside the includer over the indexed header of that name, whose
  macros then decide whether a call is a macro expansion. Such a file comes
  and goes without changing the index, so no sync would resolve the import
  again (`import_resolver.rs`, `c_macro_visibility.rs`).
- **npm, Yarn and pnpm workspace members (#3351, #2638).** An entry is
  normalized lexically before it is expanded, so `packages/*/..` names
  `packages`, where colby walks the `..` segment as a folder name and finds no
  member. An entry with a drive (`C:/x`, `C:x`) names no member on any host,
  and neither does a folder at the root named like a drive
  (`C:web`, an ordinary name on Linux and macOS), written out or found by a
  glob: the loader applies the lexical rule the other project readers apply
  (`pathutil::lexical_relative`), where colby on Linux and macOS takes `C:/x`
  for a folder `C:` of the project. A glob's `?` matches one character, where
  colby's expression matches one UTF-16 code unit, and the walk skips a folder
  whose name the index cannot store, as the scan does (`workspace_packages.rs`).
- **One folder and matching budget per workspace load (#2638).** One load
  reads each workspace entry once, by its normalized text, lists each folder
  once however many globs reach it, and reads each folder's manifest once. Its
  globs share one budget of 10,000 distinct folders, queued in the order the
  globs walk them, a folder counted when a walk queues it to list (a walk that
  stops leaves what it queued unlisted, and no walk lists a folder after one
  stops), and the load counts its work against one budget of 200,000 steps: a
  glob matching one folder's
  name, each place a negated glob may be at matching one folder of a member's
  path, and an exact entry, or a `**` that matches no folder, naming its
  folder each take one; a wildcard match takes one for each 32 of its byte
  pairs (its segment's bytes times the name's), the first of them that step;
  compiling a wildcard segment's expression, a positive or a negated glob's,
  takes 500 for each 32 bytes of the segment; and probing a member folder's
  manifest, or an ohpm member's for its `main`, takes 18, its first 4 KiB
  included, and each further 4 KiB it reads 220. The rates follow the costs measured: the worst for a match, a
  compile and a piece, and a small manifest's for a probe. So one load
  compiles at most 12,800 bytes of segment and 400 expressions, matches at
  most 6.4 million byte pairs beyond the first 32 of each match, probes at
  most about 10,500 member manifests (each after the step that names its
  folder) and, with ohpm members' probes, which take no such step, at most
  11,111 manifests (200,000 / 18), and reads at most about 3.6 MiB of them
  past their first 4 KiB, however many entries it reads, and a monorepo whose
  members' manifests each pass 4 KiB stops at the budget after about 840
  members (each takes 1 + 18 + 220 steps or more). A probe's first 4 KiB is
  counted at a small manifest's rate, while 4 KiB of dense JSON, an object
  of short keys or an array of numbers, costs a probe many times that to
  parse, and 4 KiB of an ohpm manifest more still, its comments and
  trailing commas stripped first. So a load that probes one such member
  manifest through the many paths links inside the project can give it, or
  many such ohpm manifests, each its own file (an ohpm manifest is read once
  a load however many paths name it), does more work than its steps count.
  A charge past those first steps is taken only when the budget holds it
  whole; otherwise its work is not done: a walk stops there and no later
  walk lists a folder, a folder whose negation check, probe or read the
  budget refuses is no member, no import of an ohpm name whose `main` probe
  or read it refuses resolves, though its folder stays a member's, and later
  entries go on with the steps left. Once a budget
  is spent, the walks stop where they are, as a single glob's does at its
  folder budget, and list no more folders. A load that stops at either
  budget makes the process warn once for each project. colby gives each glob its own budget
  of 10,000 folders, lists a folder for each glob that reaches it and bounds
  neither a glob's matching, a negated glob's or an exact entry's, nor its
  compiles or manifest reads, so a root manifest that repeats `**`, lists
  many globs, exact entries or negated globs over the same folders, or writes
  long wildcard segments, multiplies what one load lists, matches, compiles
  and reads, and entries that together pass either budget find members a
  Rust load does not (`workspace_packages.rs`).
- **ohpm workspace members (W7-24a1).** The walk for `oh-package.json5` lists
  each directory in name order, where colby reads `readdir` order, which
  decides what its directory budget cuts; it follows no link to a directory
  or a manifest; a manifest over the file-size limit is not read; and a
  manifest that does not parse once its comments and trailing commas are
  stripped reads as none, where colby's `jsonc-parser` recovers a partial
  value. A member's manifest is read for its `main` under the workspace
  load's step budget, once a load for each file however many names, or paths
  through links inside the project, point at it, where colby reads it whole
  for each name; no import of a name whose manifest probe or read the budget
  refuses resolves, neither the bare name nor a path into its folder, so
  nothing is guessed there, and no shorter member's folder takes its
  imports, while the folder, which the `file:` dependency names without the
  read, stays a member's: the ArkUI router and emitter bridges scope its
  files by it, and the member map's digest names it, as when the read fits
  (`workspace_packages.rs`, `synthesis/arkui.rs`).
- **Erlang macro uses (W7-24d, OD-B58).** A `?X` or `?X(…)` use binds only a
  `-define` of its name: the file's own, else that of the one header
  (`.hrl`) defining it. A same-named type, record or function never answers
  it, another module's define is no candidate, and a macro two headers
  define links neither, as no `-include` is read. colby matches the macro's
  name like any other reference: on rebar3, 833 `?config(…)` uses (Common
  Test's macro, from a header outside the project) bound a vendored
  module's `-type config()` (`name_matcher.rs`).
- **A JavaScript class's member-expression base (G26).** A JavaScript or
  JSX class's `extends` is a reference to its base as written: a name
  (`extends Base`) or a member expression (`extends React.Component`); a
  call (`extends mixin(Base)`) builds a class and names none. colby reads
  only a name there (`tree-sitter.ts`'s `class_heritage` branch takes an
  `identifier` or a `type_identifier`), so a member-expression base is no
  reference at all. Here it
  resolves through the file's imports like any other reference
  ([`languages.md`](../languages.md)): `base.Base` under
  `import * as base from './base'` is an `extends` edge to that module's
  `Base`. A head bound from a package (`React` from `react`), or one nothing
  binds, leaves the reference unresolved, even when the project declares a
  class of its last segment's name, so a React class component adds an
  unresolved reference and no edge. It is kept because the base is the one
  the source writes, and a member-expression base that names a project
  module's class gets the `extends` edge colby's graph lacks (`walker.rs`).
- **A JavaScript walk by a type's name (#2726).** A JavaScript or JSX
  typed call whose type lacks the method climbs only edges, and only for a
  type the call's own file writes: a typed local, a field or a `new`
  expression. When that file declares a class or interface of the name, the
  walk is that declaration's own (`esInheritedMethod`) and nothing else.
  Otherwise it starts from the one class the file can see. A file that
  imports the name sees only the class the import binds, however many
  classes share the name, and only when that class has the name as the file
  writes it and the call's language (an `import { Widget as W }` walks
  nothing for `W`, and a `.jsx` file's import of a `.js` class nothing, as
  in colby); it sees none when the import is a package's, resolves to
  nothing or binds a function or another value. A file that declares the
  name itself as no class sees none; any other file sees the only class of
  the name in the call's language, and none among several. From there it
  climbs each class's own `extends` edge, and a class whose `extends`
  resolves to nothing ends the walk. A value imported from another module
  or awaited from another module's function walks nothing (next entry).
  colby falls back to `esClassSupertypes`, which unions the supertypes of
  every class of the name at every level: a value of an imported `Widget`
  reached another module's `Widget` base, the first by name, a `Widget`
  imported as another module's function or declared as the file's own
  reached the project class `Widget`'s base, a class two levels up was any
  class of its base's name, and a known class whose bases lack the method
  gave way to a namesake's. A `Widget` imported from a package walks
  nothing in colby either (`tsOutsideTypeDeclaration`). Only a JavaScript
  or JSX walk climbs this way; a TypeScript, TSX, Vue, Svelte or Astro walk
  of a type the call's own file writes keeps colby's union
  (`name_matcher.rs`).
- **An imported TS/JS value, or one awaited from another module's
  function, walks no supertype (#2641, #2644, #2726).** A typed call in
  JavaScript, TypeScript, their JSX forms or a Vue, Svelte or Astro script
  whose type lacks the method walks the type's supertypes only for a type
  the call's own file writes. A value imported from another module
  (`w.render()` on the `new Widget()` of `./m`) climbs nothing, even when
  that module imports the class back from the call's own file, and when its
  class lacks the method the call keeps its import edge, where colby walks
  from the class that module's import names (the declaring file #2641 and
  #2644 pass to `esInheritedMethod`). A value awaited from a function
  another module declares (`const w = await make()`,
  `make(): Promise<Widget>` imported from `./factory`) takes only a method
  its class declares, even when the annotation names the call file's own
  class imported back, where colby walks from the class the return
  annotation names. Which class each has depends on the value's module or
  the awaited function's: their imports, a barrel they import through, a
  file that appears and answers their import, a `lib.ts` that comes ahead
  of `lib/index.ts`, a function `Widget` added beside the value. The call's
  file points to none of them, so an incremental sync that edits only those
  files could not be kept equal to a fresh index. A value awaited from a
  function the call's own file declares walks as a typed local of that file
  does: the file's annotation and imports name its class. A method the
  class declares itself is still reached, through the class that module
  names. The walk stays off until a sync can follow those import answers
  (`name_matcher.rs`).
- **A bare Pascal call reaches a namesake its scope does not declare (known
  gap).** A Pascal call written with its arguments and no receiver
  (`Paint(1)`) is matched by exact name across the project, so a free
  procedure's call reaches a method of a class its unit never names, at
  0.9 when that method is the only node of the name. colby at `461a5d87`
  links the same; since `8763586c` (#3471) colby links such a call only to
  what a scope of the call declares (a `with` subject's type first, then
  the calling routine, its class, its unit and the units it uses) and
  leaves the rest unresolved, as upstream `main` at `73c6cff6` does. The
  pascal golden pins one such edge: `Begins.pas`'s `Paint(1)` in `Click`
  links `Marks.pas`'s `TEditor::Paint` (0.9, `exact-match`), where colby at
  `73c6cff6` leaves `Paint` unresolved. Porting #3471 removes it, and the
  pascal golden is regenerated with that port. On HeidiSQL `48aaabb0`
  (fresh indexes before and after a routine's implementation stopped
  making a second node, G19), 733 of the exact-match calls that rose to
  0.9 (536 from 0.4, 197 from 0.7) reach a unit the calling file does not
  `uses`, and no ancestor of the calling class: RTL and Windows names
  (`Point`, `Assert`, `StringReplace`, `MulDiv`) link namesakes, most of
  them in `VirtualTrees.FMX.pas` and `SynEditMiscProcs.pas`. Their targets
  were the same before, at 0.4 or 0.7; they rose because the name now has
  one node. A Pascal 0.9 says that the name has one node in the project,
  not that its unit is visible from the call. Two limitations shared with
  colby at `461a5d87` touch the same calls. A class or record helper's
  methods (`TFormStyleHookHelper = class helper for TFormStyleHook`) have
  no node: the helper's declaration makes none for them, and their dotted
  implementations make none either, so a call to one stays unresolved (101
  methods on HeidiSQL without any node, 97 of them helpers'). And the
  file's routine index is built once, at its first routine body, so a
  class declared after that is not in it: its method's body falls back to
  the short name and goes to another class's namesake
  (`TWideCharPropertyFiler.WriteData`'s body under
  `TUnicodeStrings::WriteData`; 27 call lines on HeidiSQL, `walker.rs`).
- **Pascal class heads (G20).** A class or interface head the tree reads
  with an error names no parent, also when a comment or a `{$…}` directive
  comes before the error: `class sealed(TBase)` (`tree-sitter-pascal` has
  no `sealed`), `class {$IFDEF X}sealed{$ENDIF}(TBase)` and a parent list a
  conditional splits, `class({$IFDEF X}TA{$ELSE}TB{$ENDIF})`. colby at
  `461a5d87` names every parent `typeref` the tree still finds in such a
  head, the first as `extends` (`extends TBase`, and `extends TB` for the
  conditional list). An error in the class body after a clean head leaves
  the head's parents in both. An interface head's parent is `extends`
  (`IChild = interface(IParent)`) in the port, where colby reads parents
  only from a class head. A generic parent is named without its type
  arguments (`TList<Integer>` is `TList`), where colby names the parent's
  text with them. The trade-off: the port loses a real parent where the
  grammar misreads only a modifier (`sealed`), and in return names no
  parent from a head the tree recovered from, such as the one branch of a
  conditional list it happened to keep (`walker.rs`,
  `pascal_head_reads_cleanly`, `pascal_parent_name`).
- **A Go local named like a standard-library package whose source returns
  an outside type (#2489).** A call through a parameter or local named like
  a standard-library package (`log`, `context`) whose value a function of
  the project hands out links nothing when that function's node says its
  first result is a type from outside the project or a predeclared one,
  read in the function's own file (`log := global.GetSlogger()` returning
  `*zap.SugaredLogger`, `log, err := global.Open()` returning `(*zap.Logger,
  error)`), where colby's `matchGoStdlibNamedLocalCall` still takes a method
  of that function's package (0.8) or the project's one method of the name
  (0.7): `log.Info(…)` reached an adapter's `Info`. The same holds for such
  a local declared by a `var` spec that writes no type (`var log =
  global.GetSlogger()`, in a function or a `var ( … )` group) and for a
  generic function's instance (`log := global.Get[int]()`), and a `var`
  spec whose value a function of a package from outside the project hands
  out (`var log = zap.NewExample()`) links nothing, as the `:=` form already
  did, where colby takes the project's one method of the name (0.7). A
  result of the project's own type, a later name of the
  declaration and a function whose result the node does not record (a
  slice, a map) keep colby's reading, and a `var` spec still gives no
  package to prefer, so its project result takes the project's one method
  of the name (0.7). Not read: a value taken from a package-level variable
  (`log := global.Slogger`) or from a method (`log := app.Logger()`). A
  sync re-resolves the files binding such a local once the function's
  first result, the import its qualifier is bound to, or for a bare result
  the imports its file dot-imports, moves and may name no project type
  before or after, or once an alias the result names, declared in another
  file of the function's package or of a package its file dot-imports,
  changes or becomes or stops being an alias (`go_packages.rs`,
  `go_scope.rs`, `go_heads.rs`).
- **A Go package name several imports are listed under.** The import
  reader lists an unaliased import under its path's last element, so the
  standard library's `"math/rand/v2"` (package `rand`) and the project's
  `"example.com/app/site/v2"` are both listed under `v2`. Go binds a name to
  one import of a file, so the name binds the one import of a project
  package, the first when every one is from outside the project, and none
  when two or more are the project's. The readers of a qualifier go through
  that one answer: the package directory, the outside-package test, a
  declared or asserted receiver's type, a package-level value's type, a
  local's source call, a reference's qualification and the func-field
  synthesis stage. So `op *v2.Op`, `var Default *v2.Op`, a parameter
  `context *v2.Op`, `x.(*v2.Op).Run()` and `log := v2.NewOp()` call
  `site/v2`'s methods, as through `site/v2` imported alone, and never
  another package's `Op::Run`. colby takes the first import listed, the
  standard library's as gofmt sorts them, and links nothing. Through a name
  two of the project's imports share (Go would not compile the file),
  nothing links, nothing is taken for a package from outside the project,
  and no type is looked up by its name alone; an alias declared through
  such a name reads as an alias of no project type. Four readers keep the
  listing: the standard-library-name test asks whether any import listed
  under the name is a project package's, which is the import it binds when
  one is; a package-level value is not read for a name any import is
  listed under; the Go head rows and the sync lane's result facts record
  every import listed under a qualifier, since they are written without
  the module table, so a change to any of them moves the entry; and the
  synthesis stage's opaque embedding keys (implicit interfaces) read the
  first import listed, for embeddings resolution left unresolved
  (`go_packages.rs`).
- **A Go receiver declared with a type whose package is known calls only
  that package's methods.** A call or a method value through a parameter or
  local declared with a type (`r *v2.Rand`, `req := &pb.Request{}`), the
  receiver itself and not a field chain or an embedding, links no method
  when the type is written through an import of a package from outside the
  project's modules, in a project with a `go.mod`. Through a project package
  whose indexed files declare no type of the name, it links only a method
  the package declares on the name, as colby does first: `pb/ext.go`'s
  `func (r *Request) Validate()` when `pb/types.pb.go`, which declares
  `Request`, is over `max_file_size` or excluded. When the package declares
  no method of the name on it, nothing links, where colby looks the method
  up by the type's name across the project (`r.IntN(3)` where `site/v2` has
  no `Rand`: `gen.Rand::IntN`; `req.Reset()`: another package's
  `Request::Reset`). A field chain through such a receiver links nothing,
  its struct being unread. A field
  chain whose struct declares the field with such a type (`h.op.Run()`,
  `type H struct{ op *v2.Op }`) and a method promoted through such an
  embedding (`type W struct{ *v2.Op }`, then `w.Run()`) still look the
  method up by the type's name, as colby and the port did before this
  rule, so `site/v2` without an `Op` gives `a.Op::Run` (0.85, 0.9). A bare
  type name, a qualifier none of the file's imports is listed under, and an
  import the project's modules do not place but that may be the project's
  own (a relative or `/internal/` path, any path in a project with no
  `go.mod`) keep the lookup (`go_packages.rs`, `name_matcher.rs`,
  `member_value.rs`).
- **A Go local declared as an anonymous struct (#2706, upstream-equal).** Not
  a difference from colby but a recall loss the port took with it: a call
  through a local whose declaration writes a struct type literal (`var raw
  struct{ rawGroup; Extra int }`, then `raw.summary()`) links nothing, as
  colby's `goNamedType` reads no type from a type literal, where the port
  before #2706 linked the promoted `rawGroup::summary` by name at 0.65.
  Reading the literal's embedded fields for promoted methods is a candidate
  for a later round (`go_packages.rs`).
- **Swift closure overloads (#3186).** A call reads which of a type's
  overloads takes a function only when the type declares at most 64 overloads
  of the name in the file: each call reads every overload's parameters, so a
  larger set is left to the label check, which keeps the ranking's pick where
  the labels fit more than one. colby reads every set (`overloads.rs`).
- **An explicit type argument list in a call's arguments (#2553).** Counting a
  call's arguments to pick an overload, a `<` right after a `.` or a `::`
  opens a template argument list as one right after a name does, so Java's
  `put(Collections.<String, Integer>emptyMap(), 1)` passes two arguments and
  Rust's `f(convert::<u8, u16>(x), y)` two (a half-open range's `..<` opens
  none). colby's `splitCppTopLevel` (`cppTemplateArgumentsEnd`, #2553) opens a
  list only after a name, for every language whose arguments it splits, and
  splits those at their commas: the Java call counts three and picks a
  three-parameter overload (`cpp_namespaces.rs`).
- **A braceless statement's head (#2592).** A `)` right before a JS/TS call's
  name makes the call bare only when it closes the head of an `if`, a
  `while`, a `for` (`for await`) or a `with`: the port pairs it with its `(`
  over the calling file's code with comments and the contents of string,
  template and regex literals blanked, no further back than 2,000 bytes.
  colby reads every such `)` as a head's (`js_call_scope.rs`).
- **The JS/TS scope readers' reach (#2732, #3345, #3352).** The port reads a
  calling file's bindings, for a parameter or local that shadows an import, a
  braceless head and a block that holds a bare call, from the whole file's
  blanked code, and only in a file of at most 1,000,000 bytes that is not
  minified: in a larger one no binding shadows an import, where colby reads
  the calling function's own text (`js_call_scope.rs`).
- **A parameter list read as a balanced group (#2732).** A string literal in
  a parameter's default is skipped (colby's pattern ends the list at a `)`
  in `")"`), a rest parameter binds its name (colby's reads no `...` before
  the name), `(x => y)` is no list with a parameter `x`, and a list read
  together with its return type ends within 4,096 bytes
  (`js_call_scope.rs`).
- **A named function expression shadows no import (#2732, #3345).** The name
  of `run(function resolve() { … })` binds only inside the expression, so a
  later `resolve(file)` in the enclosing block keeps the file's import of
  `resolve`, and when a package's `resolve` is imported it links nothing;
  colby reads the expression's `function resolve` as a declaration of that
  block (`js_call_scope.rs`).
- **A nested declaration shadows a package's name only in its scope
  (`428b3c48`).** A bare call of a name the calling file imports from a
  package links the file's declaration of the name nested in one of its
  functions only where the declaration is in scope and nothing nearer
  rebinds the name: through the block it is declared in (a `var` through
  its function), a named function or class expression inside itself, in a
  file the scope readers don't read none, and none where a parameter of
  the name (any function's: a declaration's, an expression's, an arrow's
  or a method's; or a `catch` clause's), a lone arrow parameter or a `for`
  head's `const`, `let` or `var` of the name, written outside the
  declaration, holds at the call. A parameter list right after a type
  argument list's `<` or after `extends` binds nothing, and one right
  after a `:` holds only up to its first assigning `=`; a function type's
  list anywhere else (a later type argument, a curried annotation's inner
  list, a type parameter's default) still rebinds the name.
  colby keeps a lone nested declaration by its span (`innerScopeShadows`)
  and reads its block only when the file declares the name more than once
  (`jsDeclarationsInScope`), so a call written after a callback that
  declares the name links the callback's declaration (`js_call_scope.rs`).
- **A parameter or `for` head binding takes a bare call from the file's
  declarations (#3352).** Of a calling file's several declarations of a
  name, a bare call where a parameter of the name (any function's: a
  declaration's, an expression's, an arrow's or a method's; or a `catch`
  clause's), a lone arrow parameter or a `for` head's declaration of the
  name holds links none written outside that binding:
  `[1].forEach((setup) => setup())` in a `describe` callback that declares
  `setup` calls the parameter. A parameter list right after a type
  argument list's `<` or after `extends` binds nothing, so
  `wrap<(setup: number) => void>(() => setup())` calls the block's
  `setup`. One right after a `:` holds only up to the first `=` outside
  its brackets, where an annotation's initializer starts, so
  `const run: (setup: number) => void = wrap(() => setup())` calls it
  too, and an object property's or a conditional's arrow whose body
  assigns, `{ f: (setup) => x = setup() }`, links the call after the `=`
  as colby does. A function type's list anywhere else is read as an
  arrow's and still takes the call: a later type argument
  (`wrap<string, (setup: number) => void>(() => setup())`), a curried
  annotation's inner list
  (`const b: (x: number) => (setup: number) => void = wrap(() => setup())`)
  and a type parameter's default (`<T = (setup: number) => void>`).
  colby's `jsDeclarationsInScope` reads only each declaration's block,
  which holds the call (`js_call_scope.rs`).
- **A JSX tag and a local that shadows its import (#2732, #3345).** A JSX
  tag's reference keeps the tag rules (`jsx_tags.rs`, upstream #2442) and is
  not dropped when a local shadows the file's import of its name: the
  port's jsx-render pass reads a parent's children from its tags' reference
  edges, the first of a name standing for every tag of it, so a nested
  function's local `Button` would become what the outer function renders.
  colby's pass reads each parent's tags off its own text (`name_matcher.rs`).
- **A JSX tag's local bindings (#2676, #2677, #2611).** A tag whose name the
  parent, a function around it or the file at its top binds, by
  destructuring too, renders only what that function declares inside itself,
  as in colby, judged once for the tag's reference (`jsx_scopes.rs`): the
  functions around a parent are found by their span's lines and columns,
  where colby compares lines alone, and of several components of the name
  the binder declares the first by line and column is taken, where colby
  takes the first its lookup lists. A tag outside every function, which the
  file or a top-level value renders, is a local where a binding of the name
  written before it holds at it below the file's top: a test callback's
  `const`, `let` or `var`, its parameter or a function it declares. It
  renders only a component the innermost such binding declares itself (a
  node starting in its declaration, the value it assigns included, as a
  function `forwardRef(function Probe(…) {…})` wraps; the value runs to its
  statement's end, where without a semicolon a line ending in a type
  argument list's `>` or a non-null `!`, `vi.fn() as unknown as FC<{}>`,
  ends it unless the next line starts with an operator), else nothing, so
  each of two tests that declare a stub of the name renders its own, and a
  `vi.fn()`, a `let` assigned later or a parameter renders nothing. colby
  reads every line its owner owns for a `const`, `let` or `var` of the name,
  wherever it holds, so a second test's tag of an imported name renders
  nothing there and the import here, and takes the first stub its lookup
  lists. The port reads blocks and top-level patterns from the file's
  blanked code, which does not read JSX: a closing tag's `/`, and a
  self-closing tag's after an expression attribute (`<Icon size={2} />`),
  reads as a regular expression's start (`{on && <b>x</b>}</div>`) and an
  apostrophe in JSX text as a string to the line's end. A file where such a
  literal hides a brace, or whose braces do not balance, gets neither
  reading (two such lines can hide a `}` and a `{` and balance with every
  block between them shifted), its tags outside every function keeping what
  they resolve to and its top-level destructuring binding nothing. colby
  reads those through a JSX-aware view of the code (`jsxCode`).
- **A wrapper's own declaration (#2738).** A wrapper component
  (`styled(Inner)`, `memo(Inner)`) renders the component of the name it
  wraps that its file declares at its top, a node no function, method,
  component, class, constant or variable holds (a top-level object's
  property function is its constant's) and that starts outside every bracket
  of the file's blanked code (a TS namespace's member or a declaration in an
  `if` or a bare block, which no node holds, is none; where that code does
  not read the file's blocks soundly or its brackets do not pair, the node
  reading alone decides), else what the file's import of the name resolves
  to in the project (`synthesis/jsx.rs`). colby's `wrappedChild` hands the
  name to `jsxChild`, which takes a node of the name anywhere in the file
  before the import, so a module-level `styled(Inner)` beside a function's
  own `const Inner`, a namespace's or a block's, reads that local there and
  the imported `Inner` here
  (`src/resolution/callback-synthesizer.ts:2113-2182` at `461a5d87`).
- **A namespace merged with an imported function (#3345).** A member call on
  a function imported by name links a declaration written directly in a
  `namespace` of the function's name at the top level of the function's
  file, read from the file's blanked code: the port indexes a namespace's
  members under their own names, where colby reads the namespace path. A
  deeper path (`f.a.b()`) links nothing, and sync follows the namespaces
  through lane B's digest of the file (`import_resolver.rs`,
  `binding_facts.rs`).
- **A namespace's class as an annotation (G24, KEEP-RUST).** A local or
  parameter annotated as `lib.LRUCache` after `import * as lib` is typed by
  the class the namespace's module declares, as `new lib.LRUCache()` is in
  both engines; colby's annotation pattern reads only a capitalized type, so
  its call stays untyped and goes on to the name strategies. Where the
  import binds the member to no project declaration (a package, a module
  that does not export it, a path that finds nothing) the annotation is
  passed over here too, and the call goes on as colby's does. An imported
  value's declaration written that way is read under the same condition:
  winston's `const logger: winston.Logger` leaves `logger.warn()` on the
  value. A class field annotated that way reads as before
  (`name_matcher.rs`, `import_resolver.rs`).
- **A constructed object of a class from outside the project (`0d46dba0`,
  KEEP-RUST).** `new Client().get()` with `Client` imported from a package,
  or by an import that finds no project node, links no project method;
  colby's `newReceiverClass` takes the import's exported name and looks the
  class up by it, so a project namesake's method takes the call. An import
  that ends at an import statement names no class for any typed receiver,
  where colby passes that statement's file (`ts_typed_receivers.rs`).
- **A constructed object or field element of a class the file cannot see
  (B-TS3, KEEP-RUST).** `new Runner().go()` or `new lib.Runner().go()`,
  where the call's file neither imports nor declares the class (by its last
  name or the namespace head), and two or more project files outside
  `.d.ts` declare a class or interface of the name, links nothing; colby's
  `matchNewReceiverCall` takes the first by name. One such class, or a
  library's declarations, is still the class. An import-equals alias
  (`import B = require("B/B")`) binds no head here, so typescript's
  `tests/cases/projects/MultipleLevels/root.ts` `new B.B().Create()` links
  nothing where colby guesses the first `B`. A field element
  (`this.items[0].save()`, `items: Item[]`) whose class the call's file
  neither imports nor declares links nothing however many files declare one,
  as a typed local's unbound type does (#1566): with one project `Item`, or
  a library's `Uint16Array` from its `.d.ts`, colby's element lookup takes
  that class's method and this port gives no edge. The answer reads the
  call's file alone, so a sync that adds or removes a namesake elsewhere
  leaves the call as a fresh index does; counting namesake files, as the
  constructed object does, would make an edit of another file move a call
  whose name holds no class name to wake it by. A field element whose class
  the file imports from a package links nothing, as a constructed object
  does (`ts_typed_receivers.rs`, `name_matcher.rs`).
- **An indexed type the call's file declares (B-TS3, KEEP-RUST).** `ed:
  Widget['inputEditor']` with `Widget` declared in the call's file and not
  imported reads that declaration's own properties; a key it inherits
  through `extends`, or lacks, types nothing. colby's
  `tsIndexedPropertyType` tries every owner of the name, the call's file
  first, so another file's `Widget` the call cannot see answers. The key is
  not looked up along the declaration's own `extends` chain
  (`ts_typed_receivers.rs`).
- **A typed local's class from a package (B-TS3 review R6, left to
  B-TS4).** A local, parameter or `this.<field>` typed by a class the file
  imports from a package still takes a project class of that name here;
  colby's `matchMethodCall` gives such a type no project method unless a
  project file declares the package (`tsOutsideTypeDeclaration`, B 32
  `b210e0eb` #2645, B 37 `0c22acf3` #2656), as this port already does for
  `new Client().get()` (above) and for an indexed type (`Widget['key']`). So
  in one file `c.get()` on `c: Client` links the namesake while `new
  Client().get()` links nothing. A typed local whose import finds no project
  node takes the namesake here too. B-TS4 gives the typed local and the
  field the constructed object's answer (`name_matcher.rs`).
- **A member a `declare module` block adds to an imported type (B-TS3
  review, left to B-TS4).** A local, parameter or `this.<field>` typed
  through a namespace (`ts.SourceFile`), an alias or a default import takes
  only the methods of the declaration the import binds and of its own
  `extends` and `implements` chain. A method another file adds to that
  declaration by module augmentation, `declare module '<spec>' { … }` with
  `<spec>` the declaration's module, is not found, and the call links
  nothing: typescript's `src/services/types.ts` adds `getStart`, `getText`
  and `getLineAndCharacterOfPosition` to the compiler's `Node` and
  `SourceFile` that way, so in `src/harness/typeWriter.ts`, on a
  `ts.SourceFile` field,
  `this.currentSourceFile.getLineAndCharacterOfPosition()` stays
  unresolved, and so does `node.getText()` on a `ts.Node` parameter. No
  strategy by the receiver's name follows (`node` for `Node`); a local
  assigned an object literal keeps the literal's member. A type imported
  under its declaration's own name keeps the lookup by that name, which
  finds the augmenting interface's method. colby's chain walk
  (`tsKnownTypeCall`) reads no augmentation either; where it finds no
  method, a typed local, unlike a field, goes on to colby's lookup by the
  type's name (`resolveMethodOnType`), and a namespace annotation it does
  not read at all. B-TS4 takes the case up with B 37's chain lookup
  (`0c22acf3` #2656) (`name_matcher.rs`).
- **C++ methods generated by file-local macros (#2605, KEEP-RUST).** The
  port excludes such methods from weak name guesses before ranking or
  counting candidates. A call through an unknown receiver, such as
  `message.unknown_fields().field_count()`, keeps its previous candidates
  even when a macro defines `Descriptor::field_count`. Receiver words alone
  in `service.name()` cannot establish a `ServiceDescriptor`. A typed or
  qualified call can still reach the generated method, as can a call in its
  class or a derived class. A generated `template <>` specialization needs
  matching explicit owner and method arguments where the call is written.
  A template parameter does not pick a concrete specialization. The
  matcher reads up to four lines from the call, without template argument
  deduction. A generic lambda's `auto` parameter hides the outer
  receiver of that name while its trailing return type and body are in
  scope. When a generated return type leads to a chain of ordinary
  overloads, the last call's arguments must fit exactly one overload
  by count. An unreadable list or a tie leaves the call unresolved.
  This check runs after class lookup, so calls with different argument
  counts in the same file can still share that lookup.
  Colby exposes these methods to its name matcher under the
  same unspecialized name (`cpp-macro-methods.ts`, `name-matcher.ts`).
- **C++ receivers that fail closed (#2532, #2533, KEEP-RUST).** Each of these
  gives no edge where colby takes one reading. An `auto` local read through
  other locals (`auto x1 = x0;`, `auto x2 = x1->Next();`) is read through at
  most eight of them, counted from the one asked about; colby has no bound,
  and a few thousand such locals in one function overflowed this port's
  stack (`cpp_chains.rs`). A class that declares a data member in two
  branches of an `#if` with different types gives no type, where colby's
  `cppDataMemberIn` takes the first, which in `#if defined(OPT) … #else …
  #endif` is the build setting a switch, not the default one; several
  declarations of the caller's class that inherit the member with different
  types give none either, where colby's `cppInheritedDataMember` takes the
  first declaration's base, and so does a class that inherits it through two
  of its bases, whatever the types, at any depth, a shared base too, where
  colby takes the first base the base clause writes. A class's
  using-declaration of the member reads it from the base it names, one that
  does not depend on the template parameters too, and gives none when it
  names no base the index holds; colby reads one for a dependent base only
  (`cpp_members.rs`). A data member whose written
  type C++ lookup from its class does not place, while two or more C or C++
  classes have its last name, gives no type and no guess
  (`name_matcher.rs`). An `auto` local's or a chain's bare call finds, in
  order, a using-declaration of the name in the innermost block around the
  call that has one, the caller's class's method nodes, a method the class
  or a base only declares (no type, and for the local no guess), and then
  each namespace around the caller, innermost first, its own functions of
  the name and those its using-declarations before the call name (written
  in any block of that namespace) as one overload set whose return types
  must agree; a using-declaration written in a block, a namespace or a
  class body the call is not in is not read, as C++'s unqualified lookup
  reads it. One in the caller's class body, in a file whose braces do not
  pair, in an unnamed or inline namespace or under other namespace macros
  than the call gives no type. colby reads the namespaces after the method
  nodes (`cpp_scopes.rs`, `cpp_receivers.rs`). A call
  chained on a call's result reads the operator written before its method:
  `.` on a `std::unique_ptr` is the library's member and gives no edge, a
  value's `->` (its class's `operator->`) is left to the name strategies;
  colby's extractor writes `->` as `.` (`cpp_chains.rs`).

### Synthesis

- **Java static and private dispatch endpoints (#2820, KEEP-RUST).** The
  `interface-impl` pass excludes Java static and private method declarations
  at either end. Fixed upstream `461a5d87` can link them by name and
  parameters. For example, a subclass's static `builder()` hides the base
  class's static `builder()`; one does not override the other. Direct calls
  and the eligibility of non-Java declarations are unchanged.

- **When a sync recomputes synthesis (W7-14).** A sync recomputes every
  synthesized edge whenever it changes the index, bootstraps a lane or runs
  the orphan sweep, and when the `synthesis_version` marker is missing or at
  another version. Since W9-00 row 27 it keeps each step whose recorded
  inputs it left alone and reruns the others, and the edges are a whole
  run's; that is a mechanism, not a difference in what is synthesized.
  The passes that run do so at once on several threads in a sync as in a
  full index. colby hands only its full index's passes to its worker pool
  (`src/resolution/callback-synthesizer.ts:5425-5460` at `17395382`) and
  runs a sync's on its main thread (`src/resolution/index.ts:3068-3077`);
  both merge the passes' outputs in registry order, so that too is a
  mechanism (`synthesis/stage.rs`).
  colby decides by what changed (`src/index.ts:985-1082,1378-1409`): a
  changed file that was a synthesis input, held a synthesized edge or
  matches `hasSynthesisPattern`, a new renderable definition, a moved route,
  workspace-package map or Python root set, or references an interrupted
  resolution left pending. A handler a name picks depends on every candidate
  of that name, and an unchanged file's base edges move when a sync
  re-resolves them, which that gate does not see; its pattern holds for
  nearly every code file anyway. The
  `synthesis_inputs` table is never written, so #2565's and #2688's filter
  of its rows has nothing to filter (`synthesis/mod.rs`,
  `codegraph-watch/src/sync.rs`).
- **Jest and Vitest manual mocks (#2790).** Code that is no test resolves as
  if no `__mocks__/` file were indexed, and the Vue template pass, the
  emitter's handler lookup and the merge leave a mock out for it, as colby's
  `e69546e4` does. colby's `jsxChild` filters mocks in a lookup of its own;
  the JSX pass here draws `jsx-render` only along a `references` edge
  resolution drew, which the mockless view already decided, so it has no rule
  of its own. The React Native event channel shares the emitter's handler
  lookup here (`named_handler`), so a handler name only a mock declares falls
  back to the enclosing function, as a name no callable has does, where
  colby's channel names the mock and its merge then drops the edge. The other
  passes that pick a target by name (the object registry, the cross-tier and
  link passes, and the framework passes) have no mock filter, here as in
  colby, so a mock stays among a name's candidates, and the merge can drop an
  edge but not supply one. When a mock re-declares a name
  (`src/__mocks__/commands.ts` beside `src/commands.ts`) and no candidate in
  the same file or imported by it decides, a pass that needs a single
  candidate draws no edge from production code, where the tree without the
  mock has one. colby's cross-tier handler lookup and Expo link helper need a
  single candidate too, so colby draws none there either; its object registry
  and the framework passes marked KEEP-RUST take the first candidate by path
  instead: the edge reaches the mock, which its merge then drops, when the
  mock sorts first, and reaches the module when the module sorts first.
  As in colby, the view covers the lookups by name, lower name,
  qualified name and kind (and the method and callable lookups built on
  them), not those by file, id, file list or basename, so a Vue component
  found by its file's basename (`resolveComponent`) and an inherited member
  found by its class's name are read off the whole graph, and the
  conformance pass of chained calls resolves on the whole graph; the merge
  leaves the prerequisite steps' edges as they are
  (`crates/codegraph-resolve/src/context.rs`, `snapshot_context.rs`,
  `synthesis/stage.rs`).
- **The handler a name means (W7-14).** An emitter handler named `h` is the
  one function or method `h` of the registering file, else the one of the
  project, and nothing when either has several: an ambiguous name stays
  unresolved. A gin handler (W7-15c) follows the same rule among the Go
  functions and methods, the registering file being that of the name's first
  registration, and a React Native event handler written by name (W7-21)
  among the functions and methods; one registered under a constant event
  name is the one function or method of that name in the registering file,
  nothing when it has several and the enclosing function when it has none. colby takes the first of `getNodesByName`, the one of the file
  first by path. The passes otherwise walk colby's orders (`synthesis/stage.rs`,
  `synthesis/callback.rs`, `synthesis/go_dispatch.rs`). For the emitter, since
  `ddac1222` (#3362) colby takes a handler only from the registration's own
  scope or the file's imports, never a namesake in another file, where the port
  falls back to the project's one function of that name (v1.6.4 audit row 282);
  colby's gin and React Native passes are unchanged.
- **The handler a registry maps (W7-14d).** An object-registry handler named
  `h` follows the same rule within the first kind that has a node `h`
  (function, else class or struct, else method): the one of the registry's
  file, else the one of the project, else nothing, without falling to the
  next kind. colby takes that kind's first node of `getNodesByName`
  (`synthesis/registry.rs`).
- **The thunk a dispatch names (W7-16d, OD-B14).** A redux-thunk constant's
  `dispatch(name(…))` reaches the one candidate of the first kind that has
  one: a thunk declaration, else a constant, else a function or method of the
  dispatching file, else one of the project. Several of that kind reach
  nothing, without falling to the next kind or choosing the dispatching
  file's. colby takes that kind's first node of `getNodesByName`
  (`synthesis/framework.rs`).
- **The worker a qualified name means (W7-16d, OD-B14).** A Sidekiq enqueue
  through `A::Worker` reaches the `perform` of the one class of that qualified
  name that is a worker, and nothing when several are, even when their
  `perform` is one method (two declarations of the class on one line); it then
  does not fall back to the last segment. colby takes the first such class
  (`synthesis/framework.rs`).
- **The store a dispatch names (W7-16b, hard invariant 6).** A generated RTK
  Query hook reaches the one function of its endpoint's name in its own file.
  A Pinia factory name more than one file defines is no store, a variable a
  file binds to more than one store binds none, a call reaches the one
  function of the method's name in the store's file, and a call outside every
  function comes from the file's one component. A Vuex key reaches the one
  candidate of its first tier (the store files whose path has the key's
  namespace as a segment, or for a root key the dispatching file), else the
  project's one candidate. Several of any of them reach nothing. colby takes
  the first, and the last factory and binding (`synthesis/framework.rs`).
- **The handler a GoFrame route's bare type reaches (W7-16c, OD-B16).** A
  route whose package-qualified request type no method takes falls back to
  the methods taking the bare type, leaving out one whose qualified parameter
  is another route's request type: with `cash` and `order` both declaring a
  `ListReq` route and only `order` handling one, `GET /cash/list` reaches
  nothing. A same-package (`*ListReq`) or aliased (`*sys.DeptSearchReq`)
  parameter still links. colby keeps every method of the bare type
  (`synthesis/goframe.rs`).
- **Navigation links (W7-18a, OD-B10).** A Next.js `<Link href>` names a
  page only by a destination starting with `/`, as an internal `<a href>`
  and every other router's link do; colby skips an external `<a href>`
  only, and its table reads an absolute URL's path, so a `<Link
  href="https://…/">` (mantis's MUI links) reaches the site's own `/`. An
  Expo helper's literals name the screens of the navigation's own Expo app,
  a navigation under no Expo app reads none, and the eight-screen cap and
  the memo are per helper and app, as a navigation call matches (W7-08);
  colby reads the helper against one table for the project. The files are
  read in path order, so the navigation that first reaches a helper's
  screen, whose `registeredAt` and `navMethod` the edge carries, is the same
  on every index; colby walks `getAllFiles()` in index order. A path or a
  name two routes of a link's app carry names nothing, as for the routers'
  navigation calls (`synthesis/links.rs`).
- **How the stage writes its edges (W7-18c0).** The stage keeps the row
  of each synthesized edge it makes again unchanged, deletes the stored
  ones it no longer makes or makes differently, and inserts the new ones,
  in one transaction; the rows it leaves are the ones deleting every
  synthesized edge and inserting the new list would leave. colby's
  `publish` deletes every synthesized edge and inserts every new one
  (`src/db/synthesis-stage.ts:52-89`). Where a query lists a node's edges
  of one kind by row id, a kept synthesized edge can come before a base
  edge the same sync rewrote, as base edges a sync rewrote already come
  after the ones it kept; a fresh index writes the stage's edges after
  every base edge, as colby does (`replace_synthesized_edges` in
  `codegraph-store`).
- **A Vue template's names (W7-18c).** A tag or a handler is the one node
  of its name and kinds in the template's file, else the one of the project,
  and nothing when either has several; a tag no node is named renders the
  component Nuxt auto-imports under it only when one component has that
  Nuxt name, and a handler destructured from a composable is the one member
  of its key in the composable's file. colby takes the first in node order
  at each step. A file joins nothing unless it holds exactly one component
  (`synthesis/vue.rs`).
- **Angular templates (W7-18d, OD-B18).** A `templateUrl` template the
  index holds is read as the index holds it, so one changed since it was
  indexed reads as absent until its own sync; any other is read only where
  the scan's rules admit it whatever its extension, through no symbolic
  link, no larger than `indexing.max_file_size` and never outside the
  project root, and is recorded, so that a sync that finds it reading
  differently recomputes the stage. colby reads any file at the path. An
  inline `template:` is read only when its value is a string or template
  literal; colby takes the value's first character for the quote and reads
  from there to that character's next occurrence, so `template: tag + '…' +
  tag` reads `ag + '…' + `. A link's destination is read as a navigation
  call's is (W7-13): a relative arm, or one that leaves the site, drops out
  before the arms are matched, where colby checks only the first arm
  (`synthesis/angular.rs`).
- **A SvelteKit route's page (W7-18b).** Every page the SvelteKit table
  holds calls its own file's component, a page whose path another page of
  its app serves too (route groups `(a)/x` and `(b)/x`, which SvelteKit
  rejects as a conflict). colby walks each app's paths, each holding the
  first page in node order, so only that page is joined. A page or layout
  file joins nothing, its route or its loader, unless it holds exactly one
  component; colby takes the first (`synthesis/sveltekit.rs`).
- **JSX render (W7-14e, OD-A4).** A tag renders what its static
  `references` edge reaches, a component, function, class or value, never
  a method. colby scans a file's text for `<Name` and finds the child by
  name (`jsxChild`, `declaredComponent` and its local-binding and export
  lookups). The tags are the ones the syntax tree gives in tsx, jsx and
  JavaScript files (`extract_jsx_component_ref`, `walker.rs`, W7-28); a
  Vue or Svelte `<script>` block's are none, a Vue `lang="tsx"` block's
  included, as in colby, which folds a block into its component's
  language and reads no tag of it. In a
  JavaScript file only a tag takes React's component rules (the file's
  own value, the module a project import names, a local's tag), as
  colby's Pattern 1 reads tsx and jsx references alone
  (`jsx_tags::is_javascript_tag`). A type argument
  (`Array<Box>`, `useState<Box>()`) is no tag, where colby's pattern reads
  one. A tag outside every function renders from the value or the file
  the syntax tree gives it to; colby decides by line, and a line a value
  shares with another statement renders from no one (#2587). colby's
  default-import fallback (#2137) takes the imported file's component only
  when that file declares exactly one; a default import here binds the
  first component the file exports (`import_resolver.rs`).
- **A file that drifted since it was indexed (W7-14).** The stage reads a
  file only while its size and modification time, or its content hash, are
  the ones its file row records, the MCP engine's freshness probe; a drifted
  file reads as absent until its sync recomputes the stage, never sliced by
  its old nodes' lines. colby reads the file as it is on disk
  (`synthesis/stage.rs`). The Go steps read from that text the package an
  embedding of a type outside the index is written through, so an
  embedding in a drifted file brings no method and matches no other
  type's; colby reads it through its resolution context
  (`synthesis/go.rs`, W7-15b).
- **Mockgen's default output name (W7-15c).** A `mock_<name>.go` is a
  generated file in any directory, its file name tested alone
  (`is_mockgen_default_output`): the gRPC stub pass takes no struct of
  `svc/mock_greeter.go` for a server, and the MCP tools rank the file as
  generated without mockgen's banner. colby's `/^mock_[^/]+\.go$/` tests the
  whole path (`generated-detection.ts`), so only a root `mock_x.go` matches
  there; a nested one is generated by its banner alone, and its structs are
  candidate servers (`codegraph-core/src/file_class.rs`,
  `synthesis/go_dispatch.rs`).
- **C function pointers: a struct is one definition (W7-17a).** The
  function-pointer pass keys a registration and a dispatch by a struct
  definition and its field: each `struct` or `union` node is one, and two
  definitions with the same name and fields are two. A name means the one
  definition of that name in the project, else the one of the file's
  translation unit (the file and the files its `#include`s reach), else
  nothing; the type of a file-scope table, the one owner a field name
  falls back to, and a table entry follow the same rule, the entry's function
  being the one of its name in the table's file, else in the includer's, else
  in the project. colby keys by the name: `structLayout` keeps the last
  layout of a name, a chain walks the first with the field, and `resolveFn`
  takes the table file's first candidate, else the first
  (`synthesis/c_fnptr.rs`).
- **C function pointers: a body with conditionals (W7-17a).** A struct's
  fields are read as its definition writes them, conditionals unevaluated, an
  inline struct no node holds included (vim's `cmdname`: the whole
  `ex_cmds.h` parses to no symbol here) as the file writes it, not as the
  first includer's evaluation leaves it. From the declaration that holds a
  body's first `#if`, `#ifdef`, `#ifndef`, `#elif`, `#else`, `#endif` or
  `#include` on, a field's position may differ between translation units,
  so a positional table entry for it is not registered; a designated
  `.field = fn` still is, and a chain never walks a field the body declares
  twice. colby reads the positions as written and walks the first field of
  the name (`synthesis/c_fnptr.rs`).
- **C function pointers: what is read (W7-17a, W7-17b).** An `#include`
  resolves to an indexed file, else, as colby's does, to a file on disk under
  the project root, but only to one the scan's rules admit whatever its
  extension (the default ignores, the root `.gitignore`, `.git/info/exclude`
  and the configured include and exclude), reached through no symbolic link
  and no larger than `indexing.max_file_size`; colby reads any file there,
  excluded, ignored or linked. So a first candidate the configuration keeps
  out is no file here, and the include resolves to the second. The macro
  patterns read `\r`, `\n` and `\r\n` as line ends, not U+2028 or U+2029,
  which JavaScript's `m` flag reads too. Every file runs through every stage,
  without colby's survival filters, which skip a file only where the stage
  would find nothing, except in two cases: an initializer whose type only a
  non-indexed include aliases, which this pass registers and colby's filter
  skips (its `aliasNames` are the indexed files' object macros), and a match
  that starts before a function and runs across a line end into its
  signature line, which shifts the matches inside its body
  (`synthesis/c_fnptr.rs`, `synthesis/inputs.rs`).
- **A Go type followed through aliases (W7-15d).** The func-field pass
  follows a type through aliases and defined types at most three deep, from
  whichever name it starts. colby keeps one answer per type name and file
  whatever the depth it reached it at (`resolveMemo`): a chain four or more
  deep resolves there when the type past the third step was resolved first,
  and that type, written in the same file, resolves to nothing once the
  chain was followed first (`synthesis/go_func_field.rs`).
- **Cross-tier channels and test requests: what is read (W7-20).** A
  receiver's imported client and queue bindings, and a Laravel request
  helper's body, are read through the view: the indexed files whose text is
  the one their file rows record, as the other passes read them (W7-14).
  colby reads them from disk, a file outside the index or drifted since it
  was indexed included. The import of a receiver's head resolves as every
  import does, among the indexed files (W7-27, under Resolution above):
  where colby takes a file the configuration excludes and reads its bindings
  from disk, this pass reads the next indexed candidate's
  (`synthesis/tier.rs`).

### Extraction

- **Value references (#897, OD-8).** Always on: colby's
  `CODEGRAPH_VALUE_REFS=0` switch is not ported (`value_refs.rs`). The
  languages are colby's, jsx included (#2561).
- **Property types (W2-03d, owner 2026-10-11, OD-8).** A Kotlin or PHP
  property's declared type is a `references` edge from its field; colby reads
  none. A Swift property's type annotation is a reference too (W2-03c), which in
  `extension Socket.Option { static let none: Option = … }` reaches
  `Socket::Option`, an edge colby's graph lacks.
- **Java record accessors (`3a93f57a`).** A record component's implicit
  accessor carries a `record` decorator beside colby's docstring
  `Implicit record component accessor`, as a Lombok member carries `lombok`;
  the name-only gate reads both (`walker.rs`, `java_records.rs`). colby's
  accessor has no decorator. A known limitation shared with colby: a value
  reference's target keeps one id per name in a file, the last declared, as
  colby's `fileScopeValues.set(name, id)` does, so two local records named
  alike that each declare a same-named constant (gson `Java17RecordTest.java`'s
  two `LocalRecord`s and `thrownException`) both read the later one
  (`value_refs.rs`); left for a later round.
- **JVM initializers (#1802).** A comment between a Kotlin property's `=`
  and its initializer is skipped, so the initializer is walked; colby takes
  the comment for the initializer and walks nothing (`walker.rs`). colby
  builds a class for a Kotlin object expression (`object_literal`), whose
  members are its methods, and so does the port
  (`Tasks::job::<Runnable$anon@4>::run`); a function an accessor declares and
  a class a lambda in the initializer declares are nodes under the property.
  What a Java field's or constant's initializer, a Kotlin
  property's code or a Scala value's initializer declares, and what that
  nests (`F::r::Helper`, `Holders::built::Local::Deep`, `V::built::Loc`), is
  reached by name only from inside the declaration's own lines
  (`name_matcher.rs`); colby's `lexicalScopeOf` scopes a declaration only by
  a function or method around it, so a bare name elsewhere in the file or in
  another package reaches these. As for a type a method declares, a static
  member of a Java local class, record or enum written through the type's
  name (`Helper.make()`, `Rec.of()`, `FEnum.first()`), and a member of a
  Scala value's local class or `object` written through its name
  (`Solo.s()`), is still reached from anywhere: neither the partial match of
  a qualified name
  (`match_by_qualified_name`, any node whose qualified name ends with the
  written one, as colby's `matchByQualifiedName`) nor the receiver-word guess
  (the one method of the name, its owner sharing a word with the receiver)
  reads a scope. A chained call or one through a typed receiver still
  reaches the local type's members. A local `object` in a Scala value's block
  is a module, which the scope does not cover, as one in a `def` body: a
  `new Loc()` elsewhere, which the scoped `class Loc` no longer answers,
  reaches a local `object Loc` of the same name. The scope is read by lines
  alone: a same-named field or constant that shares a line with a nested type
  (`static int built = 0; static class built { static class L { } }`)
  confines that type's members to the line too, so `new F.built.L()` and an
  `import p.F.built.L` elsewhere stay unresolved. Scoping the partial
  qualified-name match, scoping a module under a JVM property and reading the
  scope by columns are left for a later round.
- **Java nested-type owner (#2236).** A type nested in a Java type stays
  nested when a field, constant or method named like the owning type comes
  before it (`int built = 0; interface built { class L { } }`): its owner is
  the node of that qualified name whose span, lines and columns, holds it, a
  Java type first (`owner_in_file`, `java_scope.rs`), so a class in an enum
  constant's body keeps the constant beside a same-named type that opens on
  its line after it (`built { class L { } }, X; interface built { }`).
  Incremental sync touches the class's name when its owner turns between a
  type and another node at the same lines. colby's `isJavaTypeVisible` takes
  the first node of the name that `getNodesInFile` lists, so a constant, field
  or method listed before the owning type makes `L` reachable by a bare
  `new L()` from the package and from another package with no import.
- **C/C++ alias signatures (W4-CPP-04, owner 2026-10-12, OD-8).** A
  `type_alias` node's `signature` is its declaration as written; colby records
  no aliased type (`walker.rs`).
- **C/C++ pre-parse.** In C++ the C leading attribute macro is blanked only
  with an object-like `#define` proving it; the inline-macro pass never blanks
  inside a string literal (colby spares raw strings only). In C++ a directive
  ending in an operator above a lone macro (`#include <…>`) still reads as
  going on into it, where colby reads every directive as ending at its line
  (#2709); the C++ blank of a macro opening a declaration takes such a macro
  when a declaration follows. The lone-macro blank keeps the nearest line of
  code above as it goes, so in C, C++ and Objective-C that pass reads a run of
  macros alone on their lines in time in proportion to the run; colby walks
  back from each one over the lines it has blanked, reading the run again at
  each, to the same output. C++'s whole pre-parse still takes time in
  proportion to the square of a run of capitalised macro lines: its leading
  attribute blank (`blank_cpp_leading_attribute_macros`, in place since
  v0.55.0 and shaped as colby's `blankCppLeadingAttributeMacros`) reads the
  rest of the run again from each line it starts at. C runs the C++ blank of a
  line-leading macro call before a declaration (#2773) with two readings that
  were C++'s alone before: it matches a call and pairs its parentheses in code
  only, past comments, literals and directives, where colby skips quoted text
  only (`ATTR(x /* ) */) int h(void);` loses `ATTR(…)` here and keeps it in
  colby); and past a call that no declaration follows it goes on after the
  call's `)`, where colby goes on inside its arguments (a line-leading
  `ATTR(x) int f(void);` inside a `LIST(…)` call stays here and goes in
  colby). Both stay as C++ has them: one pass serves both languages, a
  parenthesis in a comment or literal is no code tree-sitter reads, and the
  scan reads a call's arguments once. As in colby, this blank also takes an
  indented call with no `;` in a function body when the code after it starts
  like a declaration, with a letter: redis's `GET_NUMERIC_TYPE(x)` above an
  `if (…)` in `config.c` goes, so the functions that write it lose their
  reference to the macro, a loss of recall colby shares. jemalloc's tests
  write `TEST_BEGIN(test_x) {` at file scope; with the `TEST_END` above it
  blanked, C reads a function named by its declarator, `(test_x)`, with no
  reference to `TEST_BEGIN`, as colby does: no difference. Opening a damaged C
  `#if` group whose branches each balance blanks the group's own directive
  lines only, as colby does; where that leaves `#define` or `#undef` lines
  inside an initializer list outside any group, tree-sitter-c 0.24.2 drops the
  whole declaration, and colby, with its tree-sitter-c 0.20 WASM grammar,
  keeps it on the same rewritten text (betaflight's `quadSpiDefaultConfig[]`
  table in `pg/bus_quadspi.c` and the references in it go here and stay in
  colby). The C, C++ and Objective-C rewrites ported from colby leave a span
  as written where spaces for a character other than ASCII would move the
  UTF-16 column of the code after it on its line: the walker reads columns
  from the rewritten text, and colby, counting UTF-16 code units, blanks it.
  The C return-type macro check reads the line above without its `\r` (colby's
  `//.*$` keeps a CRLF line's comment, whose last word then reads as an open
  declaration) and reads at most four times the text's length in all, past
  which the C markup blank leaves the file as written. A line ended by `\r`
  alone breaks no line for the C passes' line rules or line-leading matches,
  where colby's multiline `^` starts a line after it (`lang/cpp.rs`,
  `lang/cpp_preparse.rs`, `lang/c_preparse.rs`, `lang/c_statement_macros.rs`,
  `lang/c_conditionals.rs`, `lang/foundation_enums.rs`).
- **CFML fragments.** A `<cfscript>` or `<cfquery>` body is walked in the
  file's own tree, so its ids and columns are the file's (colby re-parses the
  text and shifts its lines); a function re-kinded as a method gets a method's
  id; a top-level `var` local is no node (`walker.rs`).
- **MyBatis.** A self-closing `<sqlMap resource="…"/>` is a config's list
  entry, never a map's root (`embedded/mybatis.rs`).
- **Dart positions.** The later links of a call chain, and a call through an
  import prefix, are recorded where the chain starts (colby records them past
  the name), and resolution reads them back from there; a function declared in
  a body is qualified by the function around it (`outer::make`, colby's is
  `make`); local-scope offsets are bytes, colby's UTF-16 code units
  (`dart_chains.rs`, `dart_prefixes.rs`, `dart_local_scope.rs`,
  `dart_scope.rs`).
- **A Rust route's handler column (W7-19h).** An axum or actix builder
  route's reference to its handler sits where the handler's name is written
  (#2359), at its byte column: the Rust scope rule cuts the reference's line
  at its column as a byte offset, as tree-sitter's Rust references store
  theirs. colby stores the UTF-16 column, which its scope rule reads the
  same way; the two differ only on a line holding a non-ASCII character
  before the handler (`.route("/café", get(handlers::list))`). Route nodes'
  columns are UTF-16 code units in both (`frameworks/rust.rs`).
- **Store and RTK initializers (W7-16b).** A Vue store's or an RTK Query
  api's initializer is walked as its declaration's, skipping only what became
  a node: the store call, its wrappers, `state` and an endpoint's other
  options keep their calls, as a Zustand store's do (#693, #1862). A Vuex
  module's `export default {…}` is walked as before around its collections'
  members. colby walks none of the initializer once it finds a collection or
  an endpoint, and none of the statement once the file reads like a store
  (`walker.rs`). A function value in the parts walked is the declaration's
  reference alone, as any walked initializer's is (#2743); colby's
  declaration scan takes it for the file.
- **Store and RTK member names (W7-16b).** A collection member or an
  endpoint is named only by a static key (an identifier, or a string of
  `[A-Za-z0-9_$]` without its quotes) and qualified under its declaration
  (`useAuthStore::login`, `api::getPosts`); a `function*` value is a member
  too. colby names any key by its text without quotes, so a computed
  `[types.SET]` member is a node named `[types.SET]`, qualifies by the file
  and skips a `function*` value (`walker.rs`).
- **ArkTS grammar shapes (W7-24a2).** tree-sitter-arkts 0.3.0, where colby
  vendors 0.2.0, has no `arkui_dsl_decorator_member_expression`, gives a
  `leading_dot_expression` an `expression` field, and keeps a chain written
  after a nested component's `}` on that component's one
  `arkui_component_expression`. The extractor reads the 0.3.0 shapes and keeps
  colby's detached-chain branch, which this grammar does not produce
  (`lang/arkts.rs`, `walker.rs`).
- **Kotlin on tree-sitter-kotlin-ng 1.1.0 (#3419, `69bbb389`).** colby moved to
  a newer Kotlin grammar; the port stays on kotlin-ng 1.1.0 and rewrites what it
  cannot read to same-length text before the parse: a type body opened and
  closed on one line, an enum entry's included, ends its last member with `;`,
  an explicit backing field's `field` and the type after it become blanks, so
  its `= …` is the property's initializer, and a multi-dollar string loses its
  prefix and the `$` before each `{` of a `${` in it that is text (colby reads
  the string as written). The backing field's own type is no `references` edge
  from the property. A class's own `open()` or `inline(…)` called at the start
  of a statement has no such rewrite: kotlin-ng lexes the name as a modifier,
  the class around the call is lost, and colby's Door case (`open()` and
  `inline(1)` reached from `reopen`, `toggle` and `widen`) stays unported until
  the grammar moves. A class written on one line reads as the same class over
  several lines does: of two in a row whose head delegates through a constructor
  call (`class A : B by C() { … }`), the first one's body is its class body, as
  it is over several lines, so that class has no `calls C` for the delegation;
  kotlin-ng's reading of the text as written took the body for `C()`'s trailing
  lambda and gave it one. A `when` guard's condition ends at any line
  terminator, where colby's pattern goes on past a lone `\r`, U+2028 or U+2029:
  a guard whose `if` follows one of those keeps its bytes (`lang/kotlin.rs`).

### Scan scope

- **`addons` skipped by default in a Godot project (Godot; W7-16c, OD-B17).**
  The default `indexing.ignore_dirs` adds `addons`, a Godot project's vendored
  editor plugins, to colby's default directories (with `.godot`, the engine's
  regenerated cache). It skips an `addons` directory only when the directory
  holding it has a `project.godot`, at the root or in a Godot project in a
  subfolder; any other `addons` is first-party code and is indexed, as colby
  indexes every one: a GoFrame app's addon modules (`addons/<name>/`, which the
  GoFrame pass's addon tier tells apart) and a core directory such as hotgo's
  `api/admin/addons/`. A `project.godot` that arrives or goes moves the folder
  out of or into the index on the next sync, and the watcher watches it again
  once it is back. A custom `ignore_dirs` list in `.codegraph/config.toml`
  replaces the defaults, this reading with them: its `addons` entry, if any, is
  a plain name skipped everywhere ([`godot.md`](../godot.md);
  `codegraph-core/src/config.rs` `is_godot_addons_dir`).
- **A `.gitignore` negation keeps no default directory (upstream #2858).**
  colby merges its default ignores with the root `.gitignore` in one matcher,
  so a `!packages/legacy/dist/` line re-includes a `dist/` folder its defaults
  leave out. The port's `indexing.ignore_dirs` names are a structural prune
  the scan and the watcher apply before any pattern, so no `.gitignore` line
  re-includes such a folder; a project indexes one with its own
  `ignore_dirs` list. A `build` folder below `src/`, which the default prune
  walks for its hand-written source, is the one place a `!` line keeps the
  other files (`engine.rs` `is_build_output_below_src`,
  [CLI reference](../cli.md#live-file-watch)).
- **No rule above the project root (upstream #2858).** A project in a
  subfolder of its repository reads only its own root `.gitignore` and none
  of the repository's: colby takes the paths git ignores from
  `git ls-files -o -i --exclude-standard --directory`, which applies the
  repository root's `.gitignore` (`/proj/#tmp/`, `/proj/!keep/`) to the
  project's folders. The port reads no `.gitignore` above the project root,
  so the scan, the watcher and a full sync judge the project by files inside
  it alone; git's answer is used only to decide whether the git fast path
  may run (`git_pending.rs`).
- **A linked worktree is read from the `.git` file of every directory
  (upstream #848, #945).** colby lists a checked-out submodule's files with
  `git ls-files --recurse-submodules` and asks `classifyGitDir` only of an
  untracked nested repository and of a gitlink git did not expand, matching
  the gitdir against
  `/(^|[\\/])\.git[\\/](modules[\\/][^\\/]+[\\/])?worktrees[\\/]/`
  anywhere in it. The port asks no git and reads the `.git` file of every
  directory the scan and the watcher meet, so it also requires the gitdir to
  end at the worktree's own entry, `worktrees/<name>`: a submodule checked
  out in a project that is itself a linked worktree points at
  `.git/worktrees/<wt>/modules/<module>`, which colby's pattern matches
  though git lists the submodule, and the port indexes it as colby does.
  git names a submodule's git directory by its name, by default its path,
  so a submodule at `worktrees/two` or
  `deps/worktrees/three` points at `.git/modules/<path>` (or
  `.git/worktrees/<wt>/modules/<path>`), which also ends at a worktree's
  entry. The port reads a gitdir that ends at `modules/` and then the last
  one or more segments of the directory's project path, each compared whole,
  as the submodule checked out there and indexes it, as colby does from
  `ls-files`. The reading differs from colby's in three cases. A worktree
  checked out at a path whose last segments repeat its gitdir after
  `modules/` (the worktree `three` of the submodule `deps` checked out at
  `deps/worktrees/three`) is indexed, where colby leaves it out. In a
  project below its repository's root the module name is the path from the
  repository's root, where the project's folder, not `modules`, comes before
  the directory's project path, so a submodule whose path ends in
  `worktrees/<name>` is skipped in a linked worktree, and in a main checkout
  when the project sits directly below the repository's root and the
  submodule at `worktrees/<name>`, where colby indexes it from `ls-files`.
  A submodule whose name differs from its path (`git submodule add --name`,
  or moved with `git mv`) and ends in `worktrees/<name>` is skipped too,
  where colby indexes it
  (`codegraph-core/src/config.rs` `is_linked_worktree_dir`,
  [CLI reference](../cli.md#live-file-watch)).

### Ranking

- **Deprioritize rule limits (OD-C82).** colby keeps every non-blank
  `deprioritize` string in `codegraph.json` and compiles them all with
  node-ignore (`extractPatternList`, `src/project-config.ts:284-300`;
  `currentMatcher`, `src/index.ts:263-271`; at `461a5d87`). The port skips a
  rule longer than 4,096 bytes once normalized, and keeps at most 1,024 rules
  and 65,536 bytes of rules in one load, `codegraph.json` and `config.toml`
  together: the rule that would pass either limit is skipped with every rule
  after it, under one warning (`MAX_RULE_LEN`, `MAX_RULES` and
  `MAX_RULES_LEN`, `deprioritize.rs`; the
  [CLI reference](../cli.md#ranking-only-path-de-prioritization)). The port
  compiles each rule with globset as up to three globs, each a set of its own,
  for every `codegraph search` and MCP tool call, and without the limits the
  memory of one load grew with the rules: a rule a few MiB long took GBs,
  65,536 rules of `*` nearly 2 GB, and under a memory limit the process
  aborted. The limits bound only the memory compiling the rules takes: each
  glob that globset matches with a regex also fills a lazy DFA cache of its
  own while ranking, of up to 10 MiB, which no limit bounds.
- **Deprioritize rule syntax (#255, OD-C87).** colby compiles each
  `deprioritize` rule as a gitignore line with node-ignore 7.0.14
  (`currentMatcher`, `src/index.ts:263-271`; `package-lock.json:2159-2160`;
  at `461a5d87`), where `{` is an ordinary character (node-ignore
  `index.js:461-462`). The port has read each rule as globset globs
  since #255 (`036330cf`), where braces and classes are syntax
  (`compile_rule`, `deprioritize.rs`; the
  [CLI reference](../cli.md#ranking-only-path-de-prioritization)). The same
  text can therefore match different paths on the two sides: `{a,b}/**`
  matches the files under the folders `a` and `b` here, and those under one
  folder named `{a,b}` in colby. Anchoring differs too: a leading `/` ties a
  gitignore line to the root, while the port drops it, so `/foo` matches
  `foo` at any depth here and only at the root in colby; and a line whose
  only `/` is a trailing one matches at any depth as a gitignore line, while
  the port reads `vendor/` as `vendor/**`, which matches only the top-level
  `vendor`. The port keeps globset's syntax, because reading the rules as
  gitignore lines would change what the rules users have already written
  mean.

- **Calls on the caller's own class (`25776014`).** A receiver-less Java or
  Scala call and a `this.`, `self.` or `super.` call in Python, TypeScript or
  JavaScript (Python's `cls.` too) take the own class's member, then what the
  class inherits, then for a bare call an enclosing class's, before the
  ranking, as colby's `matchEnclosingScopeMember` does at `461a5d87`
  (`enclosing_members.rs`). The port climbs only the resolved `extends` and
  `implements` edges, in the order the clauses write them; colby falls back to
  a walk by supertype name when those edges reach nothing (Minestom's `Player
  extends LivingEntity` resolved to a nested namesake), and the port leaves
  the call to the ranking then. A walk by name can bind a namesake type's
  member at 0.9 where the index holds no edge proving the inheritance; without
  a resolved edge as evidence the port makes no new 0.9 claim, and the call
  keeps the ranking's answer, which is no worse than before. A bare call stops
  at a type with no resolved
  supertype edge whose head names a supertype: the port reads the head as the
  class-head walks do (`class_heads.rs`), where colby's pattern also takes a
  Scala constructor's typed parameter (`class X(a: Int)`) for a base list and
  stops there. A JS `self.` names no instance here, where colby's reads it as
  one unless the file uses `self` only as a receiver (the browser's global);
  a name with a non-ASCII character is not walked; and a call whose line is
  too long around its column to read, or whose class has more supertypes than
  the walk's budget, keeps the ranking's answer, and only the innermost scopes
  of a very long qualified name (a package of hundreds of segments) are read,
  where colby reads the whole line, every supertype and every scope.
- **Python's method resolution order (`25776014`).** colby's walk takes a
  class's supertypes breadth first in every language (`inheritedThrough`,
  `name-matcher.ts` at `461a5d87`). Python looks `self.m` up in the class's
  C3 method resolution order, which finishes a base's own bases before the
  next base, so with `class C(A, B)` and `class A(X)`, both `X` and `B`
  declaring `m`, colby binds `C`'s `self.m()` to `B.m` at 0.9 where Python
  calls `X.m`. The port walks a Python class's supertypes in that order,
  formed from the resolved edges at most five levels up, where colby reads
  four, as a call through a class name reads a Python class's supertypes
  (`enclosing_members.rs` `python_order`, `PYTHON_SUPERTYPE_LEVELS`): a
  hierarchy five levels deep, as netbox's test classes are, has its whole
  order formed. A class whose bases have no consistent order (Python refuses
  to create it), whose bases lead back to a type being ordered, that has more
  supertypes than the walk reads, or one of whose supertypes five levels up
  has resolved bases of its own keeps the ranking's answer. The last: the
  walk reads only five levels, and an order formed without a constraint past
  them can put the types it read otherwise than Python does (`S(A, B)`,
  `A(Y)`, `B(P)`, `P(Q)`, `Q(R)`, `R(D5)`, `D5(Y)`: Python's order is
  `S A B P Q R D5 Y`, while one formed without `D5 < Y` puts `Y` before `B`),
  so the walk does not answer through a hierarchy it reads in part, even
  where Python would agree. Other languages keep colby's breadth-first order
  of the four levels.

### Path order, not index order

Where a walk is capped or the first declaration wins, colby reads same-named
declarations in index order and the port in path order, so the cap cuts in
the same place on every index: Java supertypes (#2126), Kotlin declarations,
typealiases and receiver files, Ruby and PHP ancestries, CFML component files,
Swift's `declarationFor` and Objective-C supertypes. C/C++ namespace aliases,
openers, closers and macro aliases take the first definition in path order
(colby takes the last macro alias and closer), and same-named aliases from two
`#if` branches the first in byte order of path (colby sorted with
`localeCompare`; since `7ff2841e` it sorts by UTF-16 code unit, which agrees
with byte order for paths in the Basic Multilingual Plane, v1.6.4 audit row
65). Java's and C#'s ancestor questions (#2236) reach the top, as colby's walks
do since `v1.6.4` (`fab65e9d`, row 213), and neither depends on resolution
order: each reference site walks up from the types around it, each type once,
only as far as the names it asks, and keeps nothing once the site is done; a
written name's types are read once a pass, split into the parts a file can see
them through (its package, a single-type import, an on-demand import) and
shared by every head whose file sees them; a name no head writes is no type's
ancestor (`name_matcher.rs`, `java_scope.rs`, `csharp_types.rs`). A
Lua module member is memoised per lookup depth (`lua_scope.rs`), where colby
memoised it at the depth it was first asked for; since `v1.6.4` colby follows a
Lua re-export chain to its end (`329dd12f`, row 225), so its answer no longer
depends on resolution order, while the port's walk stops at three re-export
hops.

### The source as written

- **Java anonymous classes.** `new LinkedTreeMapIterator<…>() { … }` has the
  type it instantiates as its supertype, so its body's calls reach the base's
  methods; colby's scope rule for a bare call reads only the declaration's
  head (`java_scope.rs`). Where that rule leaves several candidates, both
  sides then walk the anonymous class's resolved supertypes from its body
  (`25776014`, `enclosing_members.rs`), and a bare call stops at an anonymous
  class whose supertype the index did not resolve rather than reach the class
  around it. An anonymous class
  keeps its supertype's path as written (`new Api.Listener() { … }` extends
  `Api.Listener`), as colby's has since `25144678` (row 112). An anonymous class
  a field initializer builds is the field's (`T::anonClass::<Runnable$anon@5>`),
  as colby's has been since #1802 (`walker.rs`). A Kotlin object expression
  (`object : Listener { … }`) is an anonymous class too
  (`Host::wire::<Listener$anon@12>`), and the members of either are named only
  inside the declaration holding the class, as colby's are since `25144678`.
- **Solidity `is` clauses.** A `//` comment drops only the rest of its line;
  colby joins the lines first, so a comment in a head drops the bases below it
  (`solidity_scope.rs`).
- **Erlang `-import` lists.** Read entry by entry, a quoted atom whole, so
  `foo/2` inside `'x,foo'/2` is not imported (`erlang_imports.rs`).
- **C/C++ macro visibility.** An `#if` expression is evaluated whole (colby
  reads a literal, one `defined` test or a bare name), and only a whole-file
  `#ifndef X` / empty `#define X` pair is an include guard, so a feature-flag
  default or a fallback function-like macro hides no call
  (`c_macro_visibility.rs`).
- **JS/TS.** A store action binds only through a store a Zustand factory
  builds on its initializer's call path (colby checks that for selectors only,
  `js_store.rs`); a field ending in `$` is a whole token (`name_matcher.rs`);
  local and default export aliases take Unicode identifiers, colby's ASCII ones
  only (`import_resolver.rs`).
- **PHP.** A class name reference is recorded by its last segment and its
  written name read back from the source; a rooted `\strlen()` keeps its `\`
  and resolves as `strlen` (`php_scope.rs`, `import_resolver.rs`). A Laravel
  route's handler class sits at the route's column 0 under the name colby's
  extraction gives it: a simple name is read as written, through the routes
  file's `use` imports and namespace as colby reads it, and a namespaced one
  (a string handler without `@`, relative to the controllers root) reaches
  no class (`php_scope.rs`). The name meant is colby's extraction before
  `8fb8b91d` (#3337), which reads an `X::class` handler through the routes
  file's `use` imports, aliases and namespace as PHP resolves it (v1.6.4 audit
  row 263).
- **Dart libraries.** Only an indexed file's directives are read, a URI whose
  path leaves the project names nothing, an export chain is followed at most 64
  libraries deep (colby recurses without a bound), and a field's initializer is
  read only at its class's member level (`dart_libraries.rs`,
  `dart_chains.rs`).
- **Shopify themes.** A marker path is probed only once it is proven lexically
  inside the project, and marker names match in any case
  (`embedded/shopify.rs`).
- **Pascal `.inc`.** An `.inc` override turns the content sniff off and the
  file stays PHP (an override never claims a built-in extension), and a file
  over the size limit keeps its extension's language (`pascal_include.rs`).

### Sync lanes

Several rules above read text across files, so an edit can change what a
reference in an unchanged file resolves to. The watch crate keeps sync lanes
for them that colby's sync has no counterpart for, each with a version marker
withdrawn before the sync's first write and restored once it has resolved
([Daemon and watch lifecycle](../architecture.md#daemon-and-watch-lifecycle)).
The Shopify theme lane also covers a scoped sync: a theme marker added or
removed converges there, where colby's needs a full sync. NestJS route naming
needs no lane: every sync renames the routes again, and one that nothing
renames any more (its app's global prefix or version, or its module's
`RouterModule` entry, went away) gets the name its file gives it back
(`frameworks/nestjs.rs`), where colby's sync keeps the old name. Express's
mount prefixes need none either: every sync composes them again and renames
only Express's own routes, so another framework's route in a mounted file
keeps its name, which colby renames, and a route that no mount renames any
more gets its file's name back (`frameworks/express.rs`), where colby's sync
keeps the old prefix. FastAPI's router prefixes (`bc45e907`) need none either:
every sync composes them again and renames only FastAPI's own routes, so a
Flask route on a FastAPI decorator's line keeps its name, which colby
renames, and a route that nothing renames any more (its mount gone, its prefix
computed, its router mounted at a second path) gets its file's name back
(`frameworks/python.rs`), where colby's sync keeps the old prefix. Spring's
config keys and Play's actions have lanes of their own (W7-19c): a config file
a sync rebuilds or removes re-resolves every reference a key can bind, since a
relaxed spelling or a second profile file moves a binding without touching
its name, and a class or action a sync adds, removes or moves into another
language re-resolves the routes lines naming it (`play_routes_version`).
So do Laravel's controllers and Drupal's handlers and hooks (W7-19d): a
class or method name a sync adds to or removes from a controller file (a
path holding `Controllers`) re-resolves the Laravel route references naming
its class or file (`laravel_routes_version`), and one a sync adds to or
removes from any PHP file re-resolves the routing files' handlers naming
the file's classes, a hook function that comes or goes every `hook_X` it
answers, and a node named `hook_X` that comes or goes the resolved
references of that name (`drupal_refs_version`). So do Rails' controllers
(W7-19e): a Ruby class, method or function name a sync adds to or removes
from any file re-resolves the Rails route references naming one of the
file's classes, or naming the file as their
`app/controllers/<controller>_controller.rb` (`rails_routes_version`).
So do Vapor's handlers (W7-19g): each Swift method or function name a file
that a sync changes declares before the change or after it re-resolves the
Vapor route handlers naming that method (`vapor_routes_version`), whether or
not the name moved, since a handler's choice also reads its candidates'
types and first lines (a `Request` parameter, an `extension A.B` line).
So do Rust's crate roots (W7-19h): a root `src/<name>.rs` or
`src/<name>/mod.rs`, or a workspace member's `src/lib.rs` or `src/main.rs`,
that a sync adds or removes, or whose file node comes or goes as it crosses
`max_file_size`, re-resolves the references named for the module or for the
member's crate, since the module rule's target is a file node that no such
name reaches (`rust_crate_roots_version`).
So do the React Native, Expo modules and Swift–Objective-C bridges (W7-21),
whose answers read what no node records: a JavaScript file's `NativeModules`
aliases and `requireNativeModule` bindings, an Objective-C file's
`RCT_EXPORT_*`, `RCT_REMAP_*` and `RCT_EXTERN_*` entries, a JVM module's name
and `@ReactMethod`s, a TurboModule spec, and whether a Swift method is
exposed to Objective-C. Each file holding any of them keeps a row of them,
which a sync's resolution reads for the files it did not change instead of
their text. A sync compares a changed file's old row with its new facts, and
its Objective-C, Java and Kotlin method names before and after: an alias or
binding that came, went or names another module re-resolves the references
written through its name; an export, `RCT_EXTERN`, JVM or spec entry that
came, went or changed, the JavaScript references whose last segment is its
JavaScript name; an Objective-C method, the Swift references whose last
segment is a base name of its selector and the JavaScript ones whose last
segment is its first keyword or the JavaScript name of an export of it; a
JVM method, the JavaScript references of its name; a Swift method that came,
went, or changed its qualified name or its exposure, the Objective-C
selectors that bridge from its name and the JavaScript names of the
`RCT_EXTERN` entries of it; and a file whose exported binding changed, its
importers, whole (`rn_bridges_version`). Since a bridge's answer below `0.9`
gives way to a candidate in its reference's own language (OD-B28, above) and
to any more confident one, a node of a changed file, of any language and
kind, that came, went, moved or changed anything else name matching reads of
it, compared once the framework nodes are back, also re-resolves the
JavaScript-family, Swift and Objective-C references whose last segment is its
name, case aside, and that such an answer resolved: an Objective-C reference
only through a selector, a JavaScript one only through an entry's JavaScript
name. A second C++ class `Cache` with a method of a Swift call's name on
`cache`, or a class renamed `Cache` in place, takes the call from the bridge
at `0.65`, as an ArkTS class `Player` takes `player.rewind()` in TypeScript.
Fabric's detection reads the
`package.json` of each directory below `packages/`, `apps/`, `modules/` and
`libraries/`, which no index holds: those listings and manifests are
JavaScript control inputs, so a manifest that comes, goes or changes there
detects again.
So do Terraform's module bridges (W7-24 cost, OD-B73): a module block's
`module.M:` references read a block's `source`, `component` and
`component = var.X` lines, a variable's `default`, the module, variable and
output names a directory declares, and the `.tf` and `.tofu` files it holds,
none of which a node records. Each Terraform file declaring a module, a
variable or an output keeps a row of those declarations in the order of its
lines, and a sync re-resolves whole every file holding a `module.M:`
reference only when a changed file's row moved, a `.tf` or `.tofu` file came
or went or gained or lost its file node, or the marker is missing
(`terraform_wiring_version`); W7-24c did so on every sync that touched a
Terraform file.
Laravel's route names need no lane: every sync recomputes them from their
qualified names, as colby's does, so a mount that goes away is undone in
both. ASP.NET's route names (W7-19f) need none either: every sync recomputes
a constant route's, an endpoint group's and an inherited attribute route's
(#3389) names from their qualified names, reading the base classes'
files again, and a route whose constant, group head or base template went
away gets its file's name back (`frameworks/aspnet.rs`), where colby's sync
keeps the old name.

A framework that arrives or goes needs no lane either: a sync whose detection
finds another framework set than the index's re-extracts and re-resolves every
file, or in `codegraph sync` rebuilds the index when that is most of it, so it
ends where a fresh index does (`sync.rs`, `control_inputs.rs`).
colby's sync detects again when what detection read has changed (`31ec9082`,
#2941), but leaves the files indexed before the change as they were and
records `frameworksChangedSinceIndex`, so that `status` recommends
`codegraph index`; in its manifest case `src/server.js` keeps no route until
then. The port keeps no such record because it leaves no file behind. Here
the port is the stronger side, the one a fresh index agrees with (v1.6.4
audit row 78).

Both sides digest a `tsconfig.json`, a `jsconfig.json` or a config an
`extends` chain reaches by what the alias loaders read of it (`extends`,
`baseUrl`, `paths`) and a `go.mod` by its module path, so an edit that moves
none of them re-resolves nothing (`80f6b505`, #2977). The port keeps the
whole text's digest in three places where colby's takes the fields
(`control_inputs.rs`): a config its loaders cannot parse, which colby digests
as an empty string, so that an edit that leaves it unparseable re-opens no
import in colby's sync and re-resolves the kind in the port's; the root `go.mod`,
because the port's framework detection reads all of it (GoFrame's
`github.com/gogf/gf` requirement, Go's non-empty file), so a requirement
added there re-resolves every Go file in the port and nothing in colby's;
and a config another JavaScript reader of the port records too (an `extends`
that names a `package.json`). The port's fields are the values its loaders
take, where colby's are the raw values, so the port reads an `extends` string
and a one-string array alike, and a `baseUrl` that is no string and none at
all, where colby's tells them apart.

Outside import resolution, a few readers still probe or read a file the
index does not hold, so a file that comes or goes without changing the index
can leave their answer where a fresh index moves it (W7-27, left for a later
round): Laravel's default `routes/api.php` prefix and a routes file's include
target (`frameworks/laravel.rs`), a Godot autoload's script
(`frameworks/godot.rs`), and a Shopify theme's root,
found by probing for its folders (`shopify_themes.rs`).

What an import answers moves without a touched name too (W7-27). colby's sync
retries the parked imports an added file can satisfy (#2392). This port's
also takes a kept file whose file node came or went across `max_file_size`
as added, and resolves again the resolved imports and path references the
same keys name: a file whose import's answer is not the target its edge
holds (an added `api.ts` ahead of the `api/index.ts` that `./api` took, a PHP
include's path as written ahead of its `.php` form) re-resolves whole, since
the import's bindings and the calls through them follow that answer. And
when the index holds a function-like macro, the files whose C or C++
`#include` spells the name or stem of a file the sync added, removed or
carried across the size limit re-resolve whole, with every file whose
include spells one of those in turn: a translation unit's include walk takes
each include's first indexed candidate and decides by what it reads whether
a call is a macro expansion (`sync.rs`, `cpp_includers.rs`). colby's sync
leaves both where they were. One shape stays different (OD-B37): a Rust
module that gains `util.rs` beside its `util/mod.rs` without the leaf a `use`
names keeps the edge into `util/mod.rs` through a sync, where a fresh index
leaves the use unresolved; rustc rejects a module with both files (E0761).

A route's module reference and a navigation call name no symbol a changed
file declares either (W7-23). colby's sync parks a route's module reference
under `module:<stem>` and retries it for an added or changed module
(#2422), reopens the references under the module keys of the barrels above
an added or changed page along import edges (#2560), reopens the routes that render a
same-file lazy value whose module changed (`reopenRouteModuleReaders`, the
sync half of #2452), and reopens the navigation calls a route that
appeared, went or was renamed may answer (`reopenNavigationsFor`, #2425).
This port does the same work with four differences of mechanism: it stores
no name tail (a tail is computed when it is read, so no schema change
rewrites old ones); none of its lanes has a ceiling (colby skips a key or a
name more than 500 references share); a reference is re-resolved at its
site rather than put back in the pending set for the sync's sweep; and the
barrels come from the module-surface rows, which record what each barrel
forwards, where colby follows the import edge an `export … from` makes
(since #2526 the port's re-export makes that edge too). Beyond colby: Vue Router's and Angular's module
references wait under their stems as React Router's do; a resolved route or
value reference whose barrel re-points goes back; the static JSX tag edge to
a lazy value, which colby draws in its jsx-render pass, follows the module
like the route; Vue Router reads a route's name and Angular a redirect from
the routes file's text, so a routes file a sync rewrites counts its routes
as changed, and an Angular file that only lazy-loads routes files scopes its
app's calls; and Angular's and React Router's calls whose destination reads
a constant in a rewritten file go back (`route_modules.rs`,
`navigation.rs`).

A reference through an import binding whose answer reads the bound module's
text moves without a touched name too (W7-31, OD-B69): `logger.info()` after
`import { logger } from './logging'` follows the class the value is made from
or annotated with, and the module its file imports that class from (#1292,
#2644), and a call through an object literal follows the binding the literal
names (#1932). colby's sync leaves such a reference where it was: its rebind
(`resurrectStaleResolutionEdges`) keys on the definitions a sync's files
gained or lost, which an edit of a value's initializer or of the import of
its class leaves alone, and its `typeFrom` re-open covers Python attribute
types only. This port reads, before a removed module's nodes go, or a
re-extracted module's whose binding facts moved (a digest row per file, over
the import mappings resolution reads from its text, its module-level values
and their namesakes; OD-B72), the import bindings other files of the
module-surface languages and Python hold into it, and re-resolves at their
sites the references each importer writes through a binding's local name,
with no ceiling; a module the surface lane re-resolves whole counts too, so
a barrel that re-points the class a value's file imports reaches the calls
through the value (`sync.rs`, `binding_facts.rs`,
`Store::import_binding_sites_into_file`, `Store::stored_refs_through_names`).

The watcher leaves one shape to the next full sync that a fresh index sees
(W7-29): a directory replaced in place by another of the same name, as a
rename onto an empty directory does, keeps a path the watcher knows, so it is
not walked and the files it brought send no event. On Linux the replaced
directory reports its own removal, which escalates to one full reconcile at
once; macOS and Windows are not verified. colby's check misses it too, since
the directory's real path does not change (`watcher.rs`).

### Watcher

- **A directory that arrives whole is walked (W7-29, OD-B63).** colby
  reconciles the whole project when a directory it did not know appears, or a
  known one now resolves to another real path: `handleDirEvent` calls
  `scheduleTreeRefresh`, which walks the watch tree again and sets
  `needsFullScan` (`src/sync/watcher.ts`, since #2025). The port walks only a
  directory it does not know, whichever event finds it first. It watches each
  directory of it just before reading it and hands the files the watch policy
  keeps, source and control files alike, to the next incremental sync, as if
  each had sent its own event. Only a directory holding more than 500 such
  files, or a symlink, makes it reconcile the whole project, the first
  reported as RECOVERING until that reconcile commits. An event naming a
  directory the watcher knows walks only the new directories it finds below
  it (`watcher.rs`).
- **The quick window (table 9.1 row 7, upstream #1397).** colby syncs one or
  two pending files after `max(100, min(300, debounce))` ms. The port waits
  `min(300 ms, debounce)`: the floor is not applied, so the wait never
  exceeds a debounce configured below it (the environment and config values
  are clamped to at least 100 ms already). A pending path counts as one file
  whether it is a file's own path or an alias of it (`queue_with_aliases`),
  and a burst that owes a full reconcile (a removed directory, a watched
  directory's permission or owner change, a control file, a sign of dropped
  events or a mount) waits the whole debounce (`watcher.rs`, `quiet_window`).
  As in colby, whose `handleChange` filters an event before `scheduleSync`,
  only an event that queues a path restarts the wait (`queue_path`).

### Diagnostics

- **Phase timings (W9-00a).** colby prints `[phase-timing] <label>: <ms>ms`
  lines on stderr when `CODEGRAPH_SYNTH_TIMINGS` is set (since `a2f3c31`).
  The port prints `codegraph-phase\t<command>\t<phase>\t<microseconds>` when
  `CODEGRAPH_PHASE_TIMINGS=1`, under its own phase names, in microseconds
  because a synthesis pass on a small project takes well under a
  millisecond; it does not read colby's variable (`diagnostics.rs`, the
  [CLI reference](../cli.md#index-diagnostics)).

### Project roots

The port checks a project root with one guard (`root_guard.rs`, OD-C15). It
keeps colby's sensitive-folder refusal (`sensitiveDirectoryRefusal`,
`src/utils.ts`; v1.6.4 audit rows 66 and 92) and refuses more. The folders and
how a path is compared are in [`mcp.md`](../mcp.md#sensitive-folders).

- **Init, index, sync and the prompt hook (OD-C26, OD-C48).** colby refuses
  a sensitive folder as an MCP `projectPath`, as the MCP default project and
  as the viewer's root. Its `init` and `index` refuse only the home
  directory, a filesystem root and the folders above the home directory
  (`unsafeIndexRootReason`, `src/directory.ts`), and its `sync`
  (`src/bin/codegraph.ts`) and prompt hook do not check. The port's `init`,
  `index` and `install --init` refuse a sensitive folder as well. Its `sync`
  checks the folder it is given, or the current one, and the project it
  finds, refuses every folder `index` refuses, and names
  `codegraph uninit --force` to remove an index an earlier version built
  there. Its prompt hook injects nothing when the folder it starts from, or
  the index it finds above it, is one, without looking above such a folder
  (`main.rs`).
- **No `--force` (OD-C26).** colby's `init --force` and `index --force` index
  the home directory, a filesystem root or a folder above the home directory
  anyway. The port has no override: `index --force` only rebuilds, and a
  project at a drive or share root is indexed from a folder below it
  ([CLI reference](../cli.md#folders-init-index-and-sync-refuse)).
- **A WSL drive root.** Under WSL the port's `init`, `index`, `sync`,
  daemon, watcher and catch-up refuse exactly `/mnt/<letter>`, which colby
  indexes like any folder; `/mnt/c/proj` is a project in both.
- **Windows network and device paths.** Every entry the guard covers refuses
  a path whose spelling or real path is not on a drive letter: a UNC share, a
  mapped network drive, a `\\.\`, `\\?\` or `\??\` device or volume path (the
  NT-namespace `\??\` is read as `\\?\`), and a drive designator that is not a
  letter (`+:\…`). The spelling is judged before anything asks the share. colby strips a Win32 namespace prefix and compares
  the rest with its lists like any other path.
- **More folders (OD-C28).** The home set adds `.kube` and `.docker` to
  colby's `.ssh`, `.gnupg`, `.aws` and `.config`, and the system set adds
  `%SystemRoot%` and its `System32` when the variable names a drive path.
- **More ways to match.** The port also compares the home folders by physical
  identity, which catches a bind mount; resolves a path that does not exist
  yet through its nearest existing ancestor; and resolves a link followed by
  `..` as the file system does, where colby folds the `..` first. Each only
  adds a refusal.
- **Case on Linux.** colby looks the system folders up lower-cased on every
  platform, so on Linux `/ETC` is refused as `/etc`. The port ignores case
  only on Windows and macOS; on Linux `/ETC` is another folder.
- **The downward scan.** colby checks the one child its scan adopts. The port
  checks every child it finds: a refused child is neither listed nor adopted,
  and it still counts, so a second child found beside it is not adopted
  either (`roots.rs`).
- **A `projectPath` that names a file (KEEP-RUST).** Both answer a file as the
  folder holding it (upstream #2982). colby checks the file's folder; the port
  first checks the file itself, by its spelling and its real path, then the
  folder holding it as spelled, then the folder holding its real path. A link
  to a file in a sensitive folder, a system folder such as `/etc` included, is
  therefore refused as that folder is, where colby answers as for the folder
  holding the link ([`mcp.md`](../mcp.md#how-an-explicit-projectpath-resolves)).
  A session that uses a relative path only when it names an index root
  (streamable HTTP, a proxied session whose client hello names no start
  folder) has no file step for a relative path: there a relative path naming
  such a file or link gets the not-indexed error, as v0.56.0 answers it, and
  only its absolute spelling is refused. colby checks a path only when it
  exists; the port checks every candidate, made absolute and with `.` and `..`
  folded as colby's `path.resolve` does, before it asks the file system
  anything about it. Before the candidates it checks the path as given, `.` and
  `..` not folded, and the real path of that spelling reads a `..` after a link
  from where the link leads: `link/..` is refused when the folder above the
  link's target is sensitive (`link` leading to `~/.ssh/sub`, or to `/etc/ssl`),
  where colby answers for the folder `link/..` folds to.

### MCP sessions

- **Automatic initialization (sunerpy/codegraph-rust#269).** colby never
  builds an index for an MCP session: its server instructions tell the agent
  to stop calling codegraph tools for a project that has no index and not to
  run `codegraph init` itself (`src/mcp/server-instructions.ts` at
  `461a5d87`, `v1.6.4`). The port's instructions have the agent tell the
  user, offer `codegraph init .` and run it only with the user's consent
  (`instructions.rs`). In addition, a user who sets
  `CODEGRAPH_MCP_AUTO_INIT=1` in a stdio server's environment lets a session
  build the index of the main git checkout root it started in, in a detached
  `codegraph init` (`auto_init.rs` in `codegraph-mcp` and in the CLI; the
  [MCP reference](../mcp.md#automatic-initialization-opt-in)). It is off by
  default, and while it is off no session builds an index.
- **A proxied session that loses its daemon (OD-C98).** colby's
  local-handshake proxy keeps such a session (#662): it serves the rest in an
  in-process engine, serves there again the requests the daemon never
  answered, and retries the daemon with backoff (`onDaemonLost`,
  `src/mcp/proxy.ts` at `1e09f1e9`). The port answers each of those requests
  with `-32603` and ends the session with status 1 (`end_after_daemon_lost`,
  `proxy.rs` in `codegraph-daemon`), so the host starts a session that
  attaches to the daemon or starts one; a server in the session's own process
  would meet the host's requests without the `initialize` the proxy answered
  ([MCP reference](../mcp.md#when-a-stdio-session-ends)).

- **No one-time warning about an older index (`737ee961`; v1.6.4 audit row
  165).** colby opens the first successful answer of a session for each project
  whose index an older extraction engine built with a warning that names both
  engines and leaves `codegraph index` to the user (`formatIndexVersionWarning`,
  `src/mcp/index-version-warning.ts` at `461a5d87`). The port never answers
  from such an index: its read gate admits only an index the running extraction
  version built, the session's own project is upgraded before it is served (by
  its daemon, or by the catch-up of a session without one), and, for the
  session's own project and in a session without a daemon
  (`CODEGRAPH_NO_DAEMON=1`), any other refusal
  names `codegraph sync` (`state_rejected_recovery`,
  `crates/codegraph-store/src/connection.rs`), or `codegraph init` while the
  index still carries the uninit tombstone, which `sync` refuses
  (`refusal_beside_the_uninit_tombstone`, the same file). In the default daemon
  mode a `projectPath` naming an older index that its daemon does not upgrade
  (one beside the tombstone, or one an older version left mid-build) is
  answered with a failure to prepare live synchronization (its daemon is not
  reachable, since none starts on that index), as before this change.
  `codegraph_status` gives colby's
  three version lines, and `Re-index recommended` reads `no` for every index it
  answers from ([MCP reference](../mcp.md#tool-usage-notes)).

### Reads while the index is written

- **Read commands and `status` read nothing under a writer (`475e56b2`,
  `01873666`; v1.6.4 audit rows 75 and 67).** colby's read commands and
  `status` open the index read-only while `codegraph index` rebuilds it, and
  answer from the graph being built: the commands add
  `An index rebuild ("codegraph index") is running in another process` on
  stderr, and `status` reports `initialized: true`, the counts so far and
  `rebuildInProgress: true` (`src/bin/codegraph.ts`). A sync does not block
  colby's readers. The port keeps its read gate closed while any process holds
  `index.lock` exclusively, a rebuild or an incremental sync: a read command
  refuses a running rebuild at once and otherwise waits up to 30 s for the
  lock, saying on stderr which writer it waits for; `status` reports no
  statistics, `initialized: false` and `rebuilding: true`, and names the
  writer on its `State:` line and in `writer` (`main.rs`:
  `resolve_required_project`, `open_for_read_command`, `cmd_status`; the
  [CLI reference](../cli.md#read-commands-and-status-while-another-process-writes-the-index)).

### Installer

- **Files the installer can't read.** colby reads an instructions file
  (`replaceOrAppendMarkedSection` and `removeMarkedSection`,
  `src/installer/targets/shared.ts`), Codex's `config.toml` (`writeMcpEntry`
  and `uninstall`, `targets/codex.ts`) and Hermes's `config.yaml` (`readText`,
  `targets/hermes.ts`) with `readFileSync(path, 'utf-8')`, which decodes bytes
  that aren't UTF-8 as U+FFFD, and an install that edits the file writes the
  decoded text back; its Hermes target reads a file it can't open as empty.
  Its JSON configs are read the same way (`readJsonFile`, `targets/shared.ts`):
  a Latin-1 `~/.claude.json` is written back with U+FFFD for each such byte,
  and one it can't open reads as `{}` and is replaced, after
  `backupUnparseableJson` warns that it will make a backup it then fails to
  make. The port creates such a file only when nothing is at its path. A file
  in another encoding, or one it can't open, is reported `Skipped (left
  unchanged)` with a note that names the file and the reason, and install,
  the `skill update` refresh and uninstall neither write nor delete it; a JSON
  config is not backed up either (`read_text_file` and `read_config`,
  `shared.rs`; the
  [CLI reference](../cli.md#codegraph-install--uninstall--wire-up-ai-agents)).
- **A byte-order mark before the first line.** colby's TOML statement scan
  (`scanTomlStatements`, `targets/toml.ts`) and Hermes's line reader
  (`splitText`, `targets/hermes.ts`) read the first line with a UTF-8
  byte-order mark in front of it, so a `[mcp_servers.codegraph]` header, a
  dotted key or `mcp_servers` written there goes unseen and install adds a
  second definition: invalid TOML, which Codex then refuses to load, or a
  second top-level `mcp_servers`, of which a YAML reader keeps one. The port
  skips the mark when it reads the first line and keeps it in front when it
  writes the file (`scan_toml_statements`, `shared.rs`; `split_text`,
  `targets/hermes.rs`).
- **Links in a project.** colby reads and writes through a linked
  instructions or config file, or a file in a linked folder, wherever the link
  leads, at both locations (`atomicWriteFileSync` and `removeFileUnlessLinked`,
  `src/installer/targets/shared.ts`). The port reads and writes through links
  the same way at the global location, but a project install, uninstall or
  refresh neither reads, changes nor deletes a file whose real location,
  through the links on disk, is outside the project or in git metadata in it
  (a part of the path named `.git`, in any case, as git takes the name), a
  link into a folder not made yet counting as leading where it would lead,
  through any folder link on the way, and reads or deletes a file in the
  project only when it is a regular file (or, for a delete, a link to a
  folder there), not a FIFO, a socket or a device,
  Kiro's old steering file included, which colby deletes unread
  (`removeSteeringEntry`, `src/installer/targets/kiro.ts`): such a file is
  reported `Skipped (left unchanged)` with a note that names it and where it
  leads, and the command exits 0 (`ProjectWrites`, `check_within_project`,
  `resolved_as_far_as_it_goes`, `is_git_metadata`, `check_readable` and
  `delete_file`, `shared.rs`, with `containment` from `codegraph-core`; the
  [CLI reference](../cli.md#codegraph-install--uninstall--wire-up-ai-agents)).
  On Linux a chain the system can't follow, counting the links in each link's
  own path, is not judged by where it would lead: it has too many links
  (`system_gives_up_on`, `shared.rs`).
- **The permissions of a file it rewrites.** colby writes a file by creating
  `<path>.tmp.<pid>` with `writeFileSync` and renaming it onto the file
  (`writeThenRename`, `src/installer/targets/shared.ts`), so the file it
  replaces takes the permissions a new file gets: a `0600`
  `~/.codex/config.toml`, or the `0600` file a link leads to, becomes `0644`
  under a `022` umask. On Linux and macOS the port gives the temporary file
  the permission bits of the file it replaces before it writes to it, so the
  file keeps them; a file it makes for the first time gets the default
  permissions, as colby's does (`keep_permissions`, `shared.rs`; the
  [CLI reference](../cli.md#codegraph-install--uninstall--wire-up-ai-agents)).

### The index folder's `.gitignore`

- **A new index folder is local-only by default (v1.6.4 audit row 153).**
  colby's `init` writes a shareable default into `.codegraph/.gitignore`
  (`GITIGNORE_CONTENT`, `src/directory.ts`: its `# CodeGraph data files`
  header, `*` and `!.gitignore`), meant to be committed, and only
  `init --local-only` makes it the lone `*` that ignores itself too. The port
  writes the lone `*` into every index folder it creates, so `--local-only`
  matters only for a folder that existed before: one built before the port
  wrote the file, one colby set up, or one holding only its config. On such a
  folder the port's `--local-only` follows colby's
  `makeGitignoreLocalOnly` (`local_only.rs`; the
  [CLI reference](../cli.md#codegraph-init---local-only--keep-the-index-folder-out-of-git)),
  with three differences:
  - colby reads the entry through a link, and writes through it; the port
    leaves a link, a junction or any entry that is not a regular file as it
    is and says why;
  - colby counts a file as untracked whenever `git ls-files --error-unmatch`
    fails, so a git that is missing, times out or refuses the repository
    (another user's, say) lets it rewrite a committed default; the port
    counts as untracked only the exit for an unmatched name and git's words
    for finding no repository in the folder or above it
    (`not a git repository (or any of the parent directories)`, git asked to
    look across file systems and past `GIT_CEILING_DIRECTORIES`), and leaves
    the file in every other case (`git_tracks`, `codegraph-watch`), a `.git`
    file naming a repository git cannot read included: git 2.55 and earlier
    word that `not a git repository: <path>`. Git's words do not tell three
    cases from no repository: git looks past a `.git` it does not recognize
    (a folder it may not read, mode `000`; a link to a repository that is
    not there, on a disk that is not mounted, say; a folder without `HEAD`)
    and then reports no repository, so the port too counts the file as
    untracked;
  - colby calls a lone `*` without a final newline your own rules; the port
    says it already ignores itself.

## Rust-only MCP behavior: project pin, output cap, node ids

MCP behavior this port has and upstream does not, by the owner's decision. The
tool schemas stay upstream's byte for byte (`golden_mcp.rs` compares each
`inputSchema`), so the differences are in what a call answers.

### `--path` pins the project

A server started with `--path`, over stdio, through the shared daemon or as
`serve --http --path`, answers a `projectPath` only when it names the project
that server answers for; any other, a nested project with an index of its own
included, gets an `isError` result whose text depends only on that project and
the path as given. A `--path` folder that is no single project answers no
`projectPath`, and such a server never lists `projectPath` as required.
Upstream's `projectPath` handling (`getCodeGraph` in `src/mcp/tools.ts` @
`494b061c`) refuses only sensitive folders: a `--path` server there opens any
indexed project a call names, as this port's servers started without `--path`
still do. The tool descriptions keep
upstream's `Use this to query other codebases`, which does not hold for a
pinned server. Where it lives: `Pin`, `pin_refusal` and `pin_admits` in
`codegraph-mcp/src/roots.rs`, both MCP front ends, the daemon proxy and the
client hello's `pinned` field
([`mcp.md`](../mcp.md#a-server-started-with---path)).

### Answer cap

Every MCP tool answer but `codegraph_export` holds at most 45,000 bytes of
text, counted after the staleness, sync and worktree notices are put in front
of it and with the closing note of a cut answer.
`CODEGRAPH_MCP_MAX_OUTPUT_BYTES` sets another limit from 4096 to 1048576
bytes, read once per process. Over MCP, file mode of `codegraph_node` stops at
the last whole line that fits the limit less 2 KiB, as well as after 2,000
lines, and answers a range whose first line does not fit by itself with that
line's size instead of the line. Upstream cuts a handler's text at 15,000
UTF-16 code units (`MAX_OUTPUT_LENGTH` and `truncateOutput` in
`src/mcp/tools.ts` @ `1e09f1e9`, `:173` and `:9602-9609`) and puts its
staleness notice in front afterwards (`withStalenessNotice`, `:3200`), so the
notice is not counted; its file view stops at 38,000 code units
(`CHAR_BUDGET`, `:8984`) and shows the first line of the range whatever its
length; neither number can be set. The port's CLI commands keep their
50,000-byte cut and 2,000-line page. Where it lives: `AnswerOptions`,
`cap_answer` and `file_page_end` in `codegraph-mcp/src/engine.rs`,
`codegraph-mcp/src/mcp_env.rs`, the one exit of both MCP front ends, and
`tool_error_call_result`, which the daemon proxy answers its own `--path`
refusals with ([`mcp.md`](../mcp.md#tool-usage-notes)).

### Node ids

An MCP answer ends a symbol's line with ` · id: <id>`, the node id
`codegraph_node` takes as `symbol`, when the answer shows that name for
another symbol too or the index holds more than one symbol of the name, file,
import and parameter nodes aside; an impact entry reads `name:line (id: <id>)`.
`CODEGRAPH_MCP_NODE_IDS=off` names no id, and `all` names every symbol's.
With `CODEGRAPH_UI_BASE_URL` set, an answer about the session's default
project also links each search, callers, callees and node line to the
viewer's `#/s/<id>` page. Upstream's answers name neither:
`formatSearchResults`, `formatNodeListEntry` and `formatImpact` in
`src/mcp/tools.ts` @ `1e09f1e9` (`:9614-9628`, `:9648-9658`, `:9686-9715`)
write a symbol's name, kind and location only. Explore answers, the CLI's
commands and the tool schemas are unchanged, and so are the MCP goldens, as
no name of the mini corpus is ambiguous. Where it lives: `SymbolMarks`,
`symbol_marks` and `read_names_more_than_once` in `codegraph-mcp/src/engine.rs`,
`names_of_several_nodes` in `codegraph-store/src/queries.rs`,
`node_ids` and `viewer_base` in `codegraph-mcp/src/mcp_env.rs`,
`about_default_project` in `codegraph-mcp/src/roots.rs`, and both MCP front
ends ([`mcp.md`](../mcp.md#node-ids-and-viewer-links)).
