//! Upstream's `reference-target-kind.test.ts` at `461a5d87` (#1796, #2055,
//! and #2692's change to the re-exported sibling-crate case): an
//! inheritance or import reference binds only a target of a kind it can
//! name, and a supertype from outside the repository binds nothing.

use crate::support::{Graph, Project, assert_edge, assert_no_edge};

/// `(source name, target name, target kind, edge kind)` of every
/// `extends` and `implements` edge.
fn inheritance(graph: &Graph) -> Vec<(String, String, String, String)> {
    graph
        .edges
        .iter()
        .filter(|edge| matches!(edge.kind.as_str(), "extends" | "implements"))
        .filter_map(|edge| {
            let source = graph.node(&edge.source)?;
            let target = graph.node(&edge.target)?;
            Some((
                source.name.clone(),
                target.name.clone(),
                target.kind.clone(),
                edge.kind.clone(),
            ))
        })
        .collect()
}

fn has(graph: &Graph, source: &str, target: &str, target_kind: &str) -> bool {
    inheritance(graph)
        .iter()
        .any(|(s, t, k, _)| s == source && t == target && k == target_kind)
}

fn failed(graph: &Graph, name: &str) -> bool {
    graph.unresolved.iter().any(|reference| {
        matches!(reference.reference_kind.as_str(), "extends" | "implements")
            && reference.reference_name == name
    })
}

fn index(files: &[(&str, &str)]) -> crate::support::Indexed {
    let mut project = Project::new();
    for (path, contents) in files {
        project = project.file(path, contents);
    }
    project.index()
}

#[test]
fn an_out_of_repo_rust_supertype_that_name_matched_a_local_enum_member_is_dropped() {
    let project = index(&[(
        "src/lib.rs",
        "use std::error::Error;\n\npub enum MapperError {\n    Error,\n    Missing,\n}\n\nimpl Error for MapperError {}\n",
    )]);
    let graph = project.graph();
    assert!(
        !has(graph, "MapperError", "Error", "enum_member"),
        "{}",
        graph.report()
    );
    assert!(failed(graph, "Error"), "{}", graph.report());
}

#[test]
fn the_false_edge_does_not_move_onto_a_same_named_local_type_alias() {
    let project = index(&[
        ("src/alias.rs", "pub type Error = String;\n"),
        (
            "src/lib.rs",
            "mod alias;\n\nuse std::error::Error;\n\npub enum MapperError {\n    Missing,\n}\n\nimpl Error for MapperError {}\n",
        ),
    ]);
    let graph = project.graph();
    assert!(
        inheritance(graph).iter().all(|(_, t, _, _)| t != "Error"),
        "{}",
        graph.report()
    );
    assert!(failed(graph, "Error"), "{}", graph.report());
}

#[test]
fn a_supertype_imported_by_an_in_repo_use_path_is_kept() {
    let project = index(&[
        (
            "src/ports.rs",
            "pub trait Sha256Port {\n    fn hash(&self) -> String;\n}\n",
        ),
        (
            "src/lib.rs",
            "mod ports;\n\nuse crate::ports::Sha256Port;\n\npub struct Hasher {\n    salt: String,\n}\n\nimpl Sha256Port for Hasher {\n    fn hash(&self) -> String { String::new() }\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert!(
        has(graph, "Hasher", "Sha256Port", "trait"),
        "{}",
        graph.report()
    );
}

/// Upstream #2692's version: re-exporting `pupil_core`'s module takes a
/// dependency on it, as Cargo requires, so the trait is reached through the
/// crate the app depends on.
#[test]
fn a_trait_reached_through_a_reexported_sibling_crate_module_is_kept() {
    let project = index(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"core\", \"app\"]\n"),
        (
            "core/Cargo.toml",
            "[package]\nname = \"pupil_core\"\nversion = \"0.1.0\"\n",
        ),
        ("core/src/lib.rs", "pub mod ports;\n"),
        (
            "core/src/ports.rs",
            "pub trait CacheStore {\n    fn get(&self);\n}\n",
        ),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\npupil_core = { path = \"../core\" }\n",
        ),
        (
            "app/src/lib.rs",
            "pub use pupil_core::ports;\n\npub mod platform;\n",
        ),
        (
            "app/src/platform.rs",
            "use crate::ports::CacheStore;\n\npub struct SafStorage {\n    root: String,\n}\n\nimpl CacheStore for SafStorage {\n    fn get(&self) {}\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert!(
        has(graph, "SafStorage", "CacheStore", "trait"),
        "{}",
        graph.report()
    );
}

#[test]
fn an_in_repo_rust_trait_still_resolves() {
    let project = index(&[(
        "src/lib.rs",
        "pub trait Mapper {\n    fn map(&self) -> u32;\n}\n\npub enum MapperError {\n    Mapper,\n}\n\npub struct Real {\n    n: u32,\n}\n\nimpl Mapper for Real {\n    fn map(&self) -> u32 { 1 }\n}\n",
    )]);
    let graph = project.graph();
    assert!(has(graph, "Real", "Mapper", "trait"), "{}", graph.report());
    assert!(
        !has(graph, "Real", "Mapper", "enum_member"),
        "{}",
        graph.report()
    );
}

#[test]
fn a_typescript_class_implementing_an_object_type_alias_is_kept() {
    let project = index(&[(
        "src/api.ts",
        "export type SearchApi = { query(q: string): string };\n\nexport class LocalSearch implements SearchApi {\n  query(q: string): string { return q; }\n}\n",
    )]);
    let graph = project.graph();
    assert!(
        has(graph, "LocalSearch", "SearchApi", "type_alias"),
        "{}",
        graph.report()
    );
}

#[test]
fn an_npm_supertype_in_a_single_file_component_is_dropped() {
    for (file, body) in [
        (
            "src/Box.svelte",
            "<script lang=\"ts\">\nimport { Serializable } from 'some-npm-pkg';\nexport class SfcBox implements Serializable {\n  n = 1;\n}\n</script>\n<div>hi</div>\n",
        ),
        (
            "src/Box.vue",
            "<script lang=\"ts\">\nimport { Serializable } from 'some-npm-pkg';\nexport class SfcBox implements Serializable {\n  n = 1;\n}\n</script>\n<template><div/></template>\n",
        ),
    ] {
        let project = index(&[
            ("package.json", "{\"name\":\"sfc\",\"version\":\"1.0.0\"}\n"),
            (
                "src/models.ts",
                "export class Serializable {\n  a = 1;\n}\n",
            ),
            (file, body),
        ]);
        let graph = project.graph();
        assert!(
            inheritance(graph)
                .iter()
                .all(|(_, t, _, _)| t != "Serializable"),
            "{file}\n{}",
            graph.report()
        );
        assert!(failed(graph, "Serializable"), "{file}\n{}", graph.report());
    }
}

/// Upstream's Astro row of the same `it.each`: an Astro frontmatter's
/// imports are read as a Svelte or Vue script's are (upstream
/// `extractImportMappings`, #815), so an npm supertype imported there binds
/// no project namesake.
#[test]
fn an_npm_supertype_in_an_astro_frontmatter_is_dropped() {
    let project = index(&[
        ("package.json", "{\"name\":\"sfc\",\"version\":\"1.0.0\"}\n"),
        (
            "src/models.ts",
            "export class Serializable {\n  a = 1;\n}\n",
        ),
        (
            "src/Box.astro",
            "---\nimport { Serializable } from 'some-npm-pkg';\nexport class SfcBox implements Serializable {\n  n = 1;\n}\n---\n<div/>\n",
        ),
    ]);
    let graph = project.graph();
    assert!(
        inheritance(graph)
            .iter()
            .all(|(_, t, _, _)| t != "Serializable"),
        "{}",
        graph.report()
    );
    assert!(failed(graph, "Serializable"), "{}", graph.report());
}

/// A supertype an Astro frontmatter imports from a relative path is the
/// class that module exports, not a namesake beside the component.
#[test]
fn an_astro_frontmatter_supertype_imported_from_a_relative_path_is_the_imported_class() {
    let project = index(&[
        ("package.json", "{\"name\":\"sfc\",\"version\":\"1.0.0\"}\n"),
        (
            "src/models.ts",
            "export class Serializable {\n  a = 1;\n}\n",
        ),
        (
            "src/legacy/models.ts",
            "export class Serializable {\n  b = 2;\n}\n",
        ),
        (
            "src/legacy/Box.astro",
            "---\nimport { Serializable } from '../models';\nexport class SfcBox implements Serializable {\n  n = 1;\n}\n---\n<div/>\n",
        ),
    ]);
    assert_edge!(project, "class SfcBox" => implements => "class Serializable @src/models.ts", resolved_by = "import");
    assert_no_edge!(project, "class SfcBox" => implements => "class Serializable @src/legacy/models.ts");
}

#[test]
fn an_sfc_supertype_imported_from_a_relative_path_is_kept() {
    let project = index(&[
        ("package.json", "{\"name\":\"sfc\",\"version\":\"1.0.0\"}\n"),
        (
            "src/models.ts",
            "export class Serializable {\n  a = 1;\n}\n",
        ),
        (
            "src/Box.svelte",
            "<script lang=\"ts\">\nimport { Serializable } from './models';\n\nexport class SfcBox implements Serializable {\n  n = 1;\n}\n</script>\n<div>hi</div>\n",
        ),
    ]);
    let graph = project.graph();
    assert!(
        has(graph, "SfcBox", "Serializable", "class"),
        "{}",
        graph.report()
    );
}

#[test]
fn an_import_never_resolves_to_a_type_member_of_its_name() {
    let project = index(&[
        (
            "src/types.ts",
            "export class Request {\n  path = '';\n  url = '';\n}\n",
        ),
        (
            "src/run.ts",
            "import * as path from 'node:path';\n\nexport function run() {\n  return path.join('a', 'b');\n}\n",
        ),
    ]);
    let graph = project.graph();
    let members: Vec<&str> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "imports")
        .filter_map(|edge| graph.node(&edge.target))
        .filter(|node| matches!(node.kind.as_str(), "property" | "field"))
        .map(|node| node.name.as_str())
        .collect();
    assert!(members.is_empty(), "{members:?}\n{}", graph.report());
}

#[test]
fn implements_binds_the_interface_of_a_value_and_interface_pair() {
    let value = "export const IFooService = createDecorator<IFooService>('fooService');\n";
    let interface = "export interface IFooService {\n  run(): void;\n}\n";
    for (label, first) in [
        ("value declared first", true),
        ("interface declared first", false),
    ] {
        let foo = format!(
            "import {{ createDecorator }} from './instantiation';\n\n{}",
            if first {
                format!("{value}{interface}")
            } else {
                format!("{interface}{value}")
            }
        );
        let project = index(&[
            (
                "src/instantiation.ts",
                "export function createDecorator<T>(id: string): { id: string } { return { id }; }\n",
            ),
            ("src/foo.ts", &foo),
            (
                "src/fooService.ts",
                "import { IFooService } from './foo';\n\nexport class FooService implements IFooService {\n  run(): void {}\n}\n",
            ),
        ]);
        let graph = project.graph();
        assert!(
            has(graph, "FooService", "IFooService", "interface"),
            "{label}\n{}",
            graph.report()
        );
        assert!(
            !has(graph, "FooService", "IFooService", "constant"),
            "{label}\n{}",
            graph.report()
        );
        assert!(!failed(graph, "IFooService"), "{label}\n{}", graph.report());
    }
}

#[test]
fn an_implements_whose_only_same_named_target_is_a_value_is_dropped() {
    let project = index(&[
        ("src/foo.ts", "export const IBarService = { id: 'bar' };\n"),
        (
            "src/barService.ts",
            "import { IBarService } from './foo';\n\nexport class BarService implements IBarService {\n  id = 'bar';\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert!(
        inheritance(graph)
            .iter()
            .all(|(_, t, _, _)| t != "IBarService"),
        "{}",
        graph.report()
    );
}

#[test]
fn class_extends_class_and_class_implements_interface_are_kept() {
    let project = index(&[(
        "src/base.ts",
        "export interface Runner { run(): void }\nexport class Base { run(): void {} }\nexport class Child extends Base implements Runner { run(): void {} }\n",
    )]);
    let graph = project.graph();
    assert!(has(graph, "Child", "Base", "class"), "{}", graph.report());
    assert!(
        has(graph, "Child", "Runner", "interface"),
        "{}",
        graph.report()
    );
}
