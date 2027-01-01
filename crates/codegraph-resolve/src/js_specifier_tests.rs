//! The import mappings and re-exports the resolver reads from a JS/TS
//! file's text: TypeScript's `type` modifier and Flow's `typeof`, comments
//! in a specifier list, ES2022 string names, JSDoc `@import`, phase imports
//! and `export type *` (upstream `ts-type-modifier-imports.test.ts`,
//! `9dc3bc3a` #1955, its describes over `extractImportMappings` and
//! `extractReExports` at `461a5d87`; the project describe is the
//! `js_reexports` probe).

use codegraph_core::types::Language;

use crate::import_resolver::{extract_import_mappings, extract_re_exports};
use crate::types::ReExport;

/// `exported->local`, as the upstream cases print a mapping.
fn mappings(content: &str) -> Vec<String> {
    mappings_in(content, Language::TypeScript)
}

fn mappings_in(content: &str, language: Language) -> Vec<String> {
    extract_import_mappings(content, language)
        .into_iter()
        .map(|m| format!("{}->{}", m.exported_name, m.local_name))
        .collect()
}

/// `exported->local@source default|named|namespace`.
fn full(content: &str) -> Vec<String> {
    extract_import_mappings(content, Language::TypeScript)
        .into_iter()
        .map(|m| {
            let shape = if m.is_namespace {
                "namespace"
            } else if m.is_default {
                "default"
            } else {
                "named"
            };
            format!("{}->{}@{} {shape}", m.exported_name, m.local_name, m.source)
        })
        .collect()
}

/// A re-export as `original->exported@source`, `*@source` or
/// `ns:name@source`.
fn re_exports(content: &str) -> Vec<String> {
    extract_re_exports(content, Language::TypeScript)
        .into_iter()
        .filter_map(|re_export| match re_export {
            ReExport::Named {
                exported_name,
                original_name,
                source,
            } => Some(format!("{original_name}->{exported_name}@{source}")),
            ReExport::Wildcard { source } => Some(format!("*@{source}")),
            ReExport::Namespace {
                exported_name,
                source,
            } => Some(format!("ns:{exported_name}@{source}")),
            _ => None,
        })
        .collect()
}

#[test]
fn an_inline_type_modifier_on_a_named_import() {
    assert_eq!(
        full("import { type Cfg, run } from './cfg';"),
        ["Cfg->Cfg@./cfg named", "run->run@./cfg named"]
    );
    assert_eq!(
        full("import { type Cfg as Config } from './cfg';"),
        ["Cfg->Config@./cfg named"]
    );
}

#[test]
fn a_type_only_import_records_no_default_named_type() {
    assert_eq!(
        full("import type { Cfg, Opts as O } from './cfg';"),
        ["Cfg->Cfg@./cfg named", "Opts->O@./cfg named"]
    );
    assert_eq!(
        full("import type Cfg from './cfg';\nimport type * as types from './types';"),
        ["default->Cfg@./cfg default", "*->types@./types namespace"]
    );
}

#[test]
fn comments_beside_a_specifier_are_ignored() {
    assert_eq!(
        mappings(
            "import {\n  // the config\n  type Cfg as Config, /* runner */ run,\n  load, // eslint-disable-line\n} from './cfg';"
        ),
        ["Cfg->Config", "run->run", "load->load"]
    );
}

#[test]
fn dollar_and_non_ascii_identifiers_are_kept() {
    assert_eq!(
        mappings(
            "import $ from 'jquery';\nimport { component$, $ as dollar, type Café } from './q';\nimport * as $$ from './all';"
        ),
        [
            "default->$",
            "component$->component$",
            "$->dollar",
            "Café->Café",
            "*->$$",
        ]
    );
}

#[test]
fn a_comma_in_a_comment_does_not_split_the_list() {
    assert_eq!(
        mappings(
            "import {\n  A, // used by foo, bar\n  B, /* one, two */\n  type/* inline */C,\n  D/**/as E,\n} from './x';"
        ),
        ["A->A", "B->B", "C->C", "D->E"]
    );
}

#[test]
fn the_markup_of_a_vue_file_is_left_alone() {
    let sfc = "<template><p>Don't panic</p></template>\n<script setup lang=\"ts\">\nimport X from 'https://esm.sh/x';\nimport { type B } from './b';\nimport C from './c';\n</script>";
    let got: Vec<String> = extract_import_mappings(sfc, Language::Vue)
        .into_iter()
        .map(|m| format!("{}@{}", m.local_name, m.source))
        .collect();
    assert_eq!(got, ["X@https://esm.sh/x", "B@./b", "C@./c"]);
}

#[test]
fn a_multi_line_jsdoc_import_binds_its_names() {
    assert_eq!(
        mappings_in(
            "/**\n * @import {\n *   Foo,\n *   Bar as B\n * } from './types'\n */\nexport function g() {}",
            Language::JavaScript
        ),
        ["Foo->Foo", "Bar->B"]
    );
    let one_line = extract_import_mappings(
        "/** @import { Foo } from './types' */\n/** @param {Foo} f */\nexport function g(f) {}",
        Language::JavaScript,
    );
    assert_eq!(
        one_line
            .iter()
            .map(|m| format!("{}@{}", m.local_name, m.source))
            .collect::<Vec<_>>(),
        ["Foo@./types"]
    );
}

#[test]
fn phase_imports_defer_is_a_modifier_and_source_binds_nothing() {
    assert_eq!(
        mappings(
            "import defer * as ns from 'x';\nimport source wasm from './m.wasm';\nimport defer from 'y';"
        ),
        ["*->ns", "default->defer"]
    );
}

#[test]
fn an_import_example_in_an_ordinary_doc_comment_is_no_jsdoc_import() {
    assert_eq!(
        mappings_in(
            "/**\n * Example:\n * import {\n *   createStore,\n * } from 'redux'\n */\nexport function createStore() {}",
            Language::JavaScript
        ),
        Vec::<String>::new()
    );
}

#[test]
fn imports_written_with_no_spaces() {
    assert_eq!(
        full("import{a as b}from\"x\";import*as ns from\"y\";"),
        ["a->b@x named", "*->ns@y namespace"]
    );
}

#[test]
fn a_type_modifier_with_no_space_and_a_default_named_type_with_extra_space() {
    assert_eq!(
        mappings("import type{ A } from './a';\nimport type*as ns from './n';"),
        ["A->A", "*->ns"]
    );
    assert_eq!(
        full("import type  from './t';\nimport type\n  from './u';"),
        ["default->type@./t default", "default->type@./u default"]
    );
}

#[test]
fn string_named_specifiers() {
    assert_eq!(
        mappings("import { \"my-fn\" as myFn, 'a b' as ab } from './m';"),
        ["my-fn->myFn", "a b->ab"]
    );
    assert_eq!(
        re_exports("export { \"my-fn\" as myFn } from './m';"),
        ["my-fn->myFn@./m"]
    );
}

#[test]
fn a_block_comment_in_a_list_ends_at_its_own_close() {
    let got: Vec<String> = extract_import_mappings(
        "import { a /* one */ } from './a';\nimport { b /* two */ } from './b';",
        Language::TypeScript,
    )
    .into_iter()
    .map(|m| format!("{}@{}", m.local_name, m.source))
    .collect();
    assert_eq!(got, ["a@./a", "b@./b"]);
}

#[test]
fn string_names_with_commas_braces_or_escaped_quotes_and_flow_typeof() {
    assert_eq!(
        mappings("import { \"a,b\" as c, 'it\\'s' as e, typeof Foo as Bar } from './a';"),
        ["a,b->c", "it's->e", "Foo->Bar"]
    );
    assert_eq!(
        re_exports("export { \"a-b\" } from './a';\nexport * as \"ns-x\" from './b';"),
        ["ns:ns-x@./b", "a-b->a-b@./a"]
    );
}

#[test]
fn flow_statement_level_typeof_and_decoded_escapes() {
    assert_eq!(
        full("import typeof { a } from 'x';\nimport typeof Foo from 'y';"),
        ["a->a@x named", "default->Foo@y default"]
    );
    assert_eq!(
        mappings("import { \"\\u0041\" as d, \"a\\nb\" as e, \"\\x41\\u0042\" as f } from 'x';"),
        ["A->d", "a\nb->e", "AB->f"]
    );
}

#[test]
fn a_large_barrel_list_has_no_length_cap() {
    let names: Vec<String> = (0..1000).map(|i| format!("Icon{i}")).collect();
    assert_eq!(
        mappings(&format!("import {{ {} }} from 'icons';", names.join(", "))).len(),
        1000
    );
    assert_eq!(
        extract_re_exports(
            &format!("export {{ {} }} from './icons';", names.join(", ")),
            Language::TypeScript
        )
        .len(),
        1000
    );
}

#[test]
fn type_stays_a_name_where_it_is_one() {
    assert_eq!(
        full(
            "import type from './t';\nimport { type } from './u';\nimport { type as kind } from './v';"
        ),
        [
            "default->type@./t default",
            "type->type@./u named",
            "type->kind@./v named",
        ]
    );
}

#[test]
fn an_inline_type_in_a_reexport_list() {
    assert_eq!(
        re_exports("export { type Cfg, run, type Opts as O } from './cfg';"),
        ["Cfg->Cfg@./cfg", "run->run@./cfg", "Opts->O@./cfg"]
    );
}

#[test]
fn export_type_star_is_a_wildcard_reexport() {
    assert_eq!(re_exports("export type * from './a';"), ["*@./a"]);
    assert_eq!(
        re_exports("export type * as Shapes from './s';"),
        ["ns:Shapes@./s"]
    );
}

#[test]
fn comments_in_a_reexport_list_are_stripped_where_a_file_wide_scan_loses_its_place() {
    assert_eq!(
        re_exports("const A = () => <p>Don't</p>;\nexport {\n  a, // old, b\n  c,\n} from './a';"),
        ["a->a@./a", "c->c@./a"]
    );
}

#[test]
fn export_must_be_a_whole_word() {
    assert_eq!(
        re_exports(
            "reexport { a } from './a';\nmyexport * from './b';\nexporttype { c } from './c';"
        ),
        Vec::<String>::new()
    );
}

#[test]
fn export_type_named_reexports() {
    assert_eq!(
        re_exports("export type { Cfg, Opts as O } from './cfg';"),
        ["Cfg->Cfg@./cfg", "Opts->O@./cfg"]
    );
}

#[test]
fn a_string_named_namespace_reexport_exports_the_namespace() {
    assert_eq!(
        re_exports("export * as \"aa\" from './a';\nexport * from './b';\n"),
        ["ns:aa@./a", "*@./b"]
    );
}
