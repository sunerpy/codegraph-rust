# Tree-sitter and custom extractor manifest

This is the contributor-facing ABI/ownership map for language extraction. Exact
crate versions are pinned in `crates/codegraph-extract/Cargo.toml` and
`Cargo.lock`; this document deliberately names crates without copying version
numbers that can drift independently.

The public taxonomy is:

- 38 code/template language IDs: 29 grammar-backed, 6 embedded/custom, and 3
  ordinary file-level formats;
- 3 additional Godot project/resource format IDs handled at file/framework level;
- `unknown`, which is an internal fallback and not supported-language coverage.

That yields 42 entries in `LANGUAGE_STRINGS`: 41 concrete IDs plus `unknown`.
`scripts/docs-check.py` derives and checks those counts from
`codegraph-core/src/types.rs`.

## Grammar-backed `LanguageSpec` implementations

`spec_for_language` in `crates/codegraph-extract/src/lang/mod.rs` is the runtime
authority. TSX and JSX are separate IDs that share their TypeScript/JavaScript
grammar crates.

| Language ID         | Grammar crate / entry    | Notes                                                                  |
| ------------------- | ------------------------ | ---------------------------------------------------------------------- |
| `typescript`, `tsx` | `tree-sitter-typescript` | TypeScript and TSX entry points                                        |
| `javascript`, `jsx` | `tree-sitter-javascript` | JS grammar includes JSX; separate specs preserve ID/extension behavior |
| `arkts`             | `tree-sitter-arkts`      | `.ets`; ArkUI DSL as 0.3.0 parses it; upstream vendors 0.2.0           |
| `python`            | `tree-sitter-python`     | `.py`, `.pyw`                                                          |
| `go`                | `tree-sitter-go`         | `.go`                                                                  |
| `rust`              | `tree-sitter-rust`       | `.rs`                                                                  |
| `java`              | `tree-sitter-java`       | `.java`                                                                |
| `c`                 | `tree-sitter-c`          | `.c`, ambiguous `.h` before source classification                      |
| `cpp`               | `tree-sitter-cpp`        | C++, Metal, and CUDA source families                                   |
| `csharp`            | `tree-sitter-c-sharp`    | `.cs`                                                                  |
| `php`               | `tree-sitter-php`        | PHP plus Drupal-style PHP extensions                                   |
| `ruby`              | `tree-sitter-ruby`       | `.rb`, `.rake`                                                         |
| `swift`             | `tree-sitter-swift`      | `.swift`                                                               |
| `kotlin`            | `tree-sitter-kotlin-ng`  | `.kt`, `.kts`; do not substitute the legacy grammar                    |
| `dart`              | `tree-sitter-dart`       | `.dart`                                                                |
| `pascal`            | `tree-sitter-pascal`     | Pascal source; DFM/FMX takes the custom path first                     |
| `scala`             | `tree-sitter-scala`      | `.scala`, `.sc`                                                        |
| `lua`               | `tree-sitter-lua`        | `.lua`                                                                 |
| `luau`              | `tree-sitter-luau`       | `.luau`                                                                |
| `objc`              | `tree-sitter-objc`       | `.m`, `.mm`, and classified headers                                    |
| `r`                 | `tree-sitter-r`          | `.r`                                                                   |
| `solidity`          | `tree-sitter-solidity`   | `.sol`                                                                 |
| `nix`               | `tree-sitter-nix`        | `.nix`                                                                 |
| `terraform`         | `tree-sitter-hcl`        | `.tf`, `.tfvars`, `.tofu`                                              |
| `erlang`            | `tree-sitter-erlang`     | `.erl`, `.hrl`, `.escript`, `.app`, `.app.src`                         |
| `cfml`              | `tree-sitter-cfml`       | script/tag entry by source; `<cfscript>`/`<cfquery>` bodies in place   |
| `gdscript`          | `tree-sitter-gdscript`   | `.gd`; framework resolution adds Godot relationships                   |

`LanguageSpec` maps grammar node types to symbols and unresolved references, and
owns language-specific name/body/signature/visibility/import behavior. Changing a
grammar or spec is a graph change unless proven otherwise by affected goldens.

## Embedded and custom paths

These run before ordinary grammar dispatch:

| Language ID    | Implementation        | Delegation / output                                                   |
| -------------- | --------------------- | --------------------------------------------------------------------- |
| `vue`          | `embedded/vue.rs`     | script regions to TypeScript/JavaScript plus component/file ownership |
| `svelte`       | `embedded/svelte.rs`  | script regions to TypeScript/JavaScript plus component/file ownership |
| `astro`        | `embedded/astro.rs`   | frontmatter/scripts/templates with source-line remapping              |
| `razor`        | `embedded/razor.rs`   | Razor/C#-like regions through custom extraction                       |
| `liquid`       | `embedded/liquid.rs`  | Liquid and Shopify template JSON custom scan                          |
| `xml`          | `embedded/mybatis.rs` | MyBatis mapper statements; generic XML remains file-level             |
| Pascal DFM/FMX | `embedded/dfm.rs`     | `.dfm`/`.fmx` detect as Pascal but bypass Pascal grammar              |

See [`embedded-extraction.md`](embedded-extraction.md) for region remapping and
merge invariants.

## File/framework-level IDs

| Language ID      | Runtime behavior                                                                                    |
| ---------------- | --------------------------------------------------------------------------------------------------- |
| `yaml`           | file-level only, Play routes files too; Spring config keys and Play routes are framework extraction |
| `twig`           | file-level only; no language symbols                                                                |
| `properties`     | file-level only; Spring config keys are framework extraction                                        |
| `godot_scene`    | `.tscn`; file-level language ID plus Godot scene resolver extraction                                |
| `godot_resource` | `.tres`; file-level language ID plus Godot resource relationships                                   |
| `godot_project`  | `project.godot`; autoload/input/plugin/framework extraction                                         |

The first three are part of the 38 public code/template language count. The three
Godot resource-format IDs are reported separately so “38 languages” does not
silently become “41” in another page.

## ABI-smoke-only grammar dependencies

`tree-sitter-yaml`, `tree-sitter-properties`, and `tree-sitter-xml` are linked and
smoke-tested even though their current production paths are file/custom level.
`tree-sitter-html`, `tree-sitter-css`, and `tree-sitter-json` are also ABI-smoke
helpers; HTML/CSS/general JSON are not standalone `Language` IDs. Shopify JSON is
claimed only by the Liquid detector, and only inside a Shopify theme under the
project root.

SQL is not a standalone language ID or extension mapping. MyBatis extraction can
emit SQL-related mapper symbols from XML without adding `.sql` source support.

## Extension and dialect classification

`builtin_language_for_ext` and embedded detection are authoritative. Notable
classifications:

- `.h` begins as C, then masked source heuristics may promote it to C++ or
  Objective-C; the file's row records the promoted language, the same one its
  nodes carry;
- after the C++ walk, the same grammar checks heads of qualified method
  definitions from file-local macros. The pass reads invocations in the
  original text and uses the preparsed file's balanced braces for scope.
  Each head is parsed with an empty body. A parse error triggers one retry
  with the C++ preparse, so attribute macros can stay in the stored signature
  even when the parser needs them blanked. Empty parentheses supply one
  empty argument to a macro with one parameter. The combined text of expanded
  heads in a file is bounded by the source file size ceiling.
- `.metal`, `.cu`, and `.cuh` use the C++ grammar with dialect-specific preparse;
- `.kt` and `.kts` pass a preparse that rewrites syntax `tree-sitter-kotlin-ng`
  1.1.0 does not read to same-length equivalents, ASCII for ASCII, so offsets,
  lines and UTF-16 columns are kept (`when` guards, multi-dollar strings and the
  literal `${` in them, explicit backing fields, and type bodies, an enum
  entry's included, opened and closed on one line, which the grammar wants ended
  with `;`); revisit it when the grammar learns them; a statement-start call
  named `open` or `inline`, which the grammar lexes as a modifier, has no such
  rewrite; a Kotlin text that does not end in a newline (a file, the source a
  branch-guard label reads, a viewer code-block slice) is parsed with one
  newline appended, which only the parser reads, because the grammar's 1.1.0
  scanner does not return on a trailing `@` or annotation; node positions and
  text still come from the original;
- Pascal source (`.pas`, `.dpr`, `.dpk`, `.lpr` and a Pascal `.inc`) passes a
  preparse that blanks, byte for byte with line breaks kept, the Delphi syntax
  `tree-sitter-pascal` does not read: a routine parameter's attribute
  (`const [ref] A`), a `for var` loop's inline variable and its type, a
  property override without a type (`property OwnsObjects;`), the directives
  of a conditional after a routine's header that holds no whole body, a
  second branch's `begin` that a conditional opens twice and an assembler
  body beside a Pascal one, an anonymous record's fields (its `record` written
  over by `string`), a re-raise and a label that ends its block; the
  directives of alternative statements where one goes become `begin`, `;`
  and `end`. Offsets and lines are kept, a node id's UTF-16 column is counted
  in the source as written, and a signature shows the attribute; a text whose
  fixes would cost more steps than a budget in proportion to its length is
  parsed as written; revisit it when the grammar learns them;
- a JavaScript or JSX file whose leading comments carry Flow's `@flow` pragma
  (not `@noflow`) is TSX, parsed with the TSX grammar after the TypeScript
  spec's preparse blanks Flow-only syntax in `.js`, `.jsx`, `.mjs` and `.cjs`
  files; its row records `tsx`, the language its nodes carry;
- `.xsjs` and `.xsjslib` use JavaScript;
- `.inc` begins as PHP; an include with no PHP open tag (`<?php`, `<?=`) and a
  line shape only Pascal writes (a compiler directive, a `;`-closed routine
  header, `unit` or `uses`, a `const`, `var` or `type` section, a `begin` …
  `end;` pair, Lazarus' `{%MainUnit}`) is Pascal, and its row records
  `pascal`; a project that maps `.inc` in `codegraph.json` turns this off,
  and its mapping, like any of a built-in extension, leaves `.inc` PHP;
- `.dfm` and `.fmx` use the Pascal language ID but custom extraction;
- `project.godot` is detected by filename because it has no extension;
- a Play routes file (`conf/routes`, a path ending in `/conf/routes`, or one
  ending in `.routes`, case-sensitive) is YAML ahead of every other rule, an
  extension override included (upstream `isPlayRoutesFile`);
- project extension overrides can claim only extensions left unclaimed by built-in
  and embedded detection.

## Contributor checks

Run the ABI smoke and relevant extraction/golden tests after any grammar change:

```bash
cargo run --locked -p codegraph-extract --example abi_smoke
cargo test --locked -p codegraph-extract
cargo test --locked -p codegraph-bench --test equivalence
```

Review `cargo tree -p codegraph-extract` for duplicate/incompatible tree-sitter
cores. Do not vendor a grammar or change a pin merely to match upstream's WASM
packaging; the Rust crate ABI and actual fixtures decide compatibility.

## Held grammar versions

`tree-sitter-swift` and `tree-sitter-scala` are pinned exactly (`=` in
`crates/codegraph-extract/Cargo.toml`), and Dependabot leaves both alone
(`.github/dependabot.yml`): each moves by hand, together with the extraction
change its new trees need.

`tree-sitter-swift` is pinned to 0.7.4. Its scanner writes the `try!` entry of a
64-bit mask as `1ULL << FAKE_TRY_BANG` (bit 33 in 0.7.4), so an MSVC build reads
`try! Foo()` as the other platforms do (upstream #2683; 0.7.3 wrote `1UL << 32`,
which a compiler with a 32-bit `long` folds to 0). The grammar is regenerated:
`if try await f() {` parses, `nil` is a `nil_literal`, and a member call after
an infix operator (`a + b.c()`) is a call of the operator expression, which the
walker names as 0.7.3's tree named it; after a prefix operator (`!a.b()`),
`try`, `await` or `unsafe`, the walker strips the wrapper and names the call as
written without it, a wrapper that 0.7.4 binds to a type's factory call inside a
chain included (`!Config.make().isOn()` parses as `.isOn()` on
`(!Config.make)()`). The probe
`pr2683_a_call_after_try_bang_links_what_it_calls` runs on every platform.

`tree-sitter-scala` is held at 0.26.3. The later releases change two node
types (`vararg`'s children and `arguments`' `indented_cases`) and grow the
parser's tables, and no Scala extraction rule here needs them.
