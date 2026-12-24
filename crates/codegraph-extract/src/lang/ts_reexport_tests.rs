//! A JS/TS re-export as the extractor records it: an import node named by
//! the module and a module reference, plus an `imports` reference for each
//! name it passes on (G22; upstream `extraction.test.ts` "a re-export
//! imports its source module", `041db101` #2526), and TypeScript 5.0's
//! `export type *` (`ts-export-type-star.test.ts`, `cf3e6bc5` #2837 and
//! `23eb3929` #2844, at `461a5d87`), which the TypeScript pre-parse reads as
//! the `export *` it is, every offset kept, while each import node keeps the
//! statement as written.

use codegraph_core::types::{Language, NodeKind};

use crate::engine::extract_source;
use crate::spec::LanguageSpec as _;

use super::tsx::TSX_SPEC;
use super::typescript::TYPESCRIPT_SPEC;

/// The issue's barrel, plus the namespace form.
const BARREL: &str = "export { FooClient, FooApiError, type FooClientOptions } from \"./client.js\";\nexport { DAYS_OF_WEEK } from \"./types.js\";\nexport type * from \"./types.js\";\nexport type * as Shapes from \"./shapes.js\";\n";

fn import_nodes(file: &str, source: &str, language: Language) -> Vec<String> {
    extract_source(file, source, Some(language))
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Import)
        .map(|node| format!("{}@{}", node.name, node.start_line))
        .collect()
}

/// upstream "a re-export imports its source module, as an import statement
/// does" (`041db101`), for each language that has the statement.
#[test]
fn a_reexport_imports_its_source_module_and_each_name() {
    let source = "export * from './star';\nexport { alpha, beta as gamma } from './named';\nexport * as ns from './space';\nexport { default as Main } from './main';\n";
    for (file, language) in [
        ("barrel.ts", Language::TypeScript),
        ("barrel.tsx", Language::Tsx),
        ("barrel.js", Language::JavaScript),
        ("barrel.jsx", Language::Jsx),
    ] {
        let result = extract_source(file, source, Some(language));
        let imports: Vec<&str> = result
            .nodes
            .iter()
            .filter(|node| node.kind == NodeKind::Import)
            .map(|node| node.name.as_str())
            .collect();
        assert_eq!(
            imports,
            ["./star", "./named", "./space", "./main"],
            "{file}"
        );
        let mut refs: Vec<String> = result
            .unresolved_references
            .iter()
            .filter(|reference| {
                reference.reference_kind == codegraph_core::types::EdgeKind::Imports
            })
            .map(|reference| format!("{}@{}", reference.reference_name, reference.line))
            .collect();
        refs.sort();
        // The names the module declares: `beta`, not `gamma`; `default` is
        // nothing a name match can find.
        assert_eq!(
            refs,
            [
                "./main@4",
                "./named@2",
                "./space@3",
                "./star@1",
                "alpha@2",
                "beta@2",
            ],
            "{file}"
        );
        assert_eq!(result.errors, Vec::<String>::new(), "{file}");
    }
}

/// `blankExportTypeStar`'s cases, through the TypeScript and TSX
/// pre-parse: the `type` of a type-only star re-export becomes spaces where
/// a statement starts, and every offset is kept.
#[test]
fn the_pre_parse_blanks_the_type_of_a_type_only_star_reexport() {
    let cases: [(&str, &str); 11] = [
        (
            "export type * from \"./types\";",
            "export      * from \"./types\";",
        ),
        (
            "export type * as Types from \"./types\";",
            "export      * as Types from \"./types\";",
        ),
        (
            "export type * as 'my types' from './types';",
            "export      * as 'my types' from './types';",
        ),
        (
            "export type *from\"./types\";",
            "export      *from\"./types\";",
        ),
        (
            "export\ttype\t*\tfrom \"./types\";",
            "export\t    \t*\tfrom \"./types\";",
        ),
        (
            "export type *\n  from \"./types\";",
            "export      *\n  from \"./types\";",
        ),
        (
            "declare module \"m\" {\n  export type * from \"./y\";\n}",
            "declare module \"m\" {\n  export      * from \"./y\";\n}",
        ),
        (
            "declare module \"m\" { export type * from \"./y\"; }",
            "declare module \"m\" { export      * from \"./y\"; }",
        ),
        (
            "export * from \"./a\"; export type * from \"./b\";",
            "export * from \"./a\"; export      * from \"./b\";",
        ),
        (
            "/* types */ export type * from \"./b\";",
            "/* types */ export      * from \"./b\";",
        ),
        (
            "export * from \"./a\";\r\nexport type * from \"./b\";\r\n",
            "export * from \"./a\";\r\nexport      * from \"./b\";\r\n",
        ),
    ];
    for (source, expected) in cases {
        for (path, blanked) in [
            ("src/a.ts", TYPESCRIPT_SPEC.pre_parse(source, "src/a.ts")),
            ("src/a.tsx", TSX_SPEC.pre_parse(source, "src/a.tsx")),
        ] {
            assert_eq!(blanked, expected, "{path}: {source:?}");
            assert_eq!(blanked.len(), source.len(), "{path}: {source:?}");
        }
    }
}

/// "leaves everything else as written".
#[test]
fn the_pre_parse_leaves_every_other_text_as_written() {
    for source in [
        "export type Star = \"*\";",
        "export type { A } from \"./a\";",
        "export { type A } from \"./a\";",
        "export * from \"./a\";",
        "export * as ns from \"./a\";",
        "// Re-export them with export type * from \"./types\".",
        "/**\n * export type * from \"./types\";\n */",
        "const hint = \"export type * from './types'\";",
    ] {
        assert_eq!(
            TYPESCRIPT_SPEC.pre_parse(source, "src/a.ts"),
            source,
            "{source:?}"
        );
    }
}

/// "a barrel in src/index.ts / src/index.tsx", LF and CRLF: no error, each
/// statement imports its module, the names it passes on are referenced, and
/// each import node keeps its statement as written, `type` included.
#[test]
fn a_barrel_with_export_type_star_parses_and_keeps_each_statement_as_written() {
    for crlf in [false, true] {
        let source = if crlf {
            BARREL.replace('\n', "\r\n")
        } else {
            BARREL.to_string()
        };
        for (file, language) in [
            ("src/index.ts", Language::TypeScript),
            ("src/index.tsx", Language::Tsx),
        ] {
            let result = extract_source(file, &source, Some(language));
            assert_eq!(result.errors, Vec::<String>::new(), "{file} crlf={crlf}");
            assert_eq!(
                import_nodes(file, &source, language),
                [
                    "./client.js@1",
                    "./types.js@2",
                    "./types.js@3",
                    "./shapes.js@4"
                ],
                "{file} crlf={crlf}"
            );
            let mut refs: Vec<String> = result
                .unresolved_references
                .iter()
                .map(|reference| format!("{}@{}", reference.reference_name, reference.line))
                .collect();
            refs.sort();
            assert_eq!(
                refs,
                [
                    "./client.js@1",
                    "./shapes.js@4",
                    "./types.js@2",
                    "./types.js@3",
                    "DAYS_OF_WEEK@2",
                    "FooApiError@1",
                    "FooClient@1",
                    "FooClientOptions@1",
                ],
                "{file} crlf={crlf}"
            );
            let signatures: Vec<String> = result
                .nodes
                .iter()
                .filter(|node| node.kind == NodeKind::Import)
                .map(|node| node.signature.clone().unwrap_or_default())
                .collect();
            assert_eq!(
                signatures,
                BARREL.lines().collect::<Vec<_>>(),
                "{file} crlf={crlf}"
            );
        }
    }
}

const DECLARE_MODULE: &str = "declare module \"sdk\" {\n  export type * from \"./types\";\n  export function connect(): void;\n}\n";

/// "in a declaration file's declare module body": the body parses, and the
/// `export type *` there reads as an import of its module.
#[test]
fn export_type_star_in_a_declare_module_body_parses() {
    let result = extract_source(
        "typings/sdk.d.ts",
        DECLARE_MODULE,
        Some(Language::TypeScript),
    );
    assert_eq!(result.errors, Vec::<String>::new());
    let imports: Vec<String> = result
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Import)
        .map(|node| node.name.clone())
        .collect();
    assert_eq!(imports, ["./types"]);
}

/// The same test's other node: the bodiless `function connect` of an
/// ambient module body, which upstream extracts since #2718.
#[test]
#[ignore = "B-JS4: a bodiless function declared in an ambient module body is extracted with #2718's port"]
fn a_bodiless_function_in_a_declare_module_body_is_a_function() {
    let result = extract_source(
        "typings/sdk.d.ts",
        DECLARE_MODULE,
        Some(Language::TypeScript),
    );
    let nodes: Vec<String> = result
        .nodes
        .iter()
        .filter(|node| node.kind != NodeKind::File)
        .map(|node| format!("{} {}", node.kind.as_str(), node.name))
        .collect();
    assert_eq!(nodes, ["import ./types", "function connect"]);
}

/// "keeps a re-export as written in a file that fails to parse": a broken
/// line elsewhere leaves the re-export's import node and signature as
/// written, and the file still reports the collapse it had.
#[test]
fn a_reexport_beside_a_broken_line_keeps_its_statement_as_written() {
    let source = "export type * from \"./types.js\";\nexport const = ;\n";
    let result = extract_source("src/broken.ts", source, Some(Language::TypeScript));
    let signatures: Vec<String> = result
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Import)
        .map(|node| node.signature.clone().unwrap_or_default())
        .collect();
    assert_eq!(signatures, ["export type * from \"./types.js\";"]);
}
