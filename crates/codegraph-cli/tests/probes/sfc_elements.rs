//! A single-file component's `<script>` element, read one way by the Vue,
//! Svelte and Astro extractors, the viewer and the component privacy rule
//! (upstream `sfc-script.ts`): a self-closing `<script … />` has no body and
//! runs on to nothing (`61776927` #2989, `de0a4eb3` #3070), a block ends at
//! `</script >` too, and a Vue `lang="tsx"` block is read with the TSX
//! grammar (`9ee6718a` #2824). Each upstream test file is one tree here.

use super::support::{Graph, Project, assert_edge, assert_no_edge, assert_unresolved};

/// `file`'s stored extraction errors, empty when it has none. The file must
/// be stored.
fn errors_of(graph: &Graph, file: &str) -> Vec<String> {
    let record = graph
        .files
        .iter()
        .find(|record| record.path == file)
        .unwrap_or_else(|| panic!("{file} is stored\n{}", graph.report()));
    match &record.errors {
        serde_json::Value::Array(errors) => errors
            .iter()
            .map(|error| error.as_str().unwrap_or_default().to_string())
            .collect(),
        _ => Vec::new(),
    }
}

/// The start lines of `file`'s nodes named `name`, sorted.
fn start_lines(graph: &Graph, file: &str, name: &str) -> Vec<i64> {
    let mut lines: Vec<i64> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == file && node.name == name)
        .map(|node| node.start_line)
        .collect();
    lines.sort_unstable();
    lines
}

/// Whether `file` holds an unresolved reference of `kind` named `name` at
/// `line`.
fn has_ref(graph: &Graph, file: &str, kind: &str, name: &str, line: i64) -> bool {
    graph.unresolved.iter().any(|reference| {
        reference.file_path == file
            && reference.reference_kind == kind
            && reference.reference_name == name
            && reference.line == line
    })
}

const PACKAGE_JSON: &str = "{\"name\":\"app\",\"dependencies\":{\"vue\":\"^3.5.0\"}}\n";

/// Upstream `vue-tsx-script.test.ts` (`9ee6718a`, #2824), its project: only
/// `.vue` files, so nothing but the Vue scripts asks for the TSX grammar.
/// Its "loads the TSX grammar for a Vue project, and not for a Svelte one"
/// is N/A (every grammar is compiled in); the Svelte half is the last
/// assertion, a `lang="tsx"` Svelte script read as JavaScript.
#[test]
fn pr2824_a_vue_tsx_script_is_read_with_the_tsx_grammar() {
    let project = Project::new()
        .file("package.json", PACKAGE_JSON)
        // The issue's file: compiler macros only.
        .file(
            "src/Title.vue",
            "<template><h1>{{ title }}</h1></template>\n<script setup lang=\"tsx\">\nwithDefaults(defineProps<{ title?: string }>(), { title: 'Hello' });\n</script>\n",
        )
        // Types and JSX together, which only the TSX grammar reads.
        .file(
            "src/Card.vue",
            "<script lang=\"tsx\">\nimport { defineComponent } from 'vue';\ninterface Props { label: string }\nfunction renderLabel(p: Props) {\n  return <span class=\"label\">{p.label}</span>;\n}\nexport default defineComponent({\n  props: { label: String },\n  setup(props) {\n    const helper = (x: number): number => x * 2;\n    return () => <div onClick={() => helper(1)}>{renderLabel(props as Props)}</div>;\n  },\n});\n</script>\n",
        )
        // Controls: TypeScript stays TypeScript, no lang stays JavaScript.
        .file(
            "src/Plain.vue",
            "<template><p>{{ n }}</p></template>\n<script setup lang=\"ts\">\ninterface Count { n: number }\nconst count: Count = { n: 1 };\nconst n = count.n;\n</script>\n",
        )
        .file(
            "src/Legacy.vue",
            "<template><p>{{ total }}</p></template>\n<script>\nexport default { computed: { total() { return sum(1, 2); } } };\nfunction sum(a, b) { return a + b; }\n</script>\n",
        )
        .file(
            "src/Shape.svelte",
            "<script lang=\"tsx\">\n  interface Shape { n: number }\n  let x = 1;\n</script>\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();

    // A macro-only script indexes without a parse warning.
    assert_eq!(errors_of(graph, "src/Title.vue"), Vec::<String>::new());

    // A script with JSX keeps its TypeScript declarations, and the calls made
    // inside the JSX.
    assert_eq!(errors_of(graph, "src/Card.vue"), Vec::<String>::new());
    assert_eq!(graph.nodes_named("interface", "Props").len(), 1, "{report}");
    assert_eq!(
        graph.nodes_matching("property Props::label").len(),
        1,
        "{report}"
    );
    // `p: Props` is a reference to the interface the script declares.
    assert_edge!(graph, "function renderLabel" => references => "interface Props");
    // `<div onClick={() => helper(1)}>{renderLabel(…)}</div>` calls both.
    assert_edge!(graph, "method Card::setup" => calls => "function helper");
    assert_edge!(graph, "method Card::setup" => calls => "function renderLabel");

    // `lang="ts"` is still TypeScript, no `lang` still JavaScript.
    assert_eq!(errors_of(graph, "src/Plain.vue"), Vec::<String>::new());
    assert_eq!(
        start_lines(graph, "src/Plain.vue", "Count"),
        [3],
        "{report}"
    );
    assert_eq!(errors_of(graph, "src/Legacy.vue"), Vec::<String>::new());
    assert_eq!(start_lines(graph, "src/Legacy.vue", "sum"), [4], "{report}");

    // Svelte has no TSX scripts: `lang="tsx"` is JavaScript there.
    assert!(
        graph.nodes_named("interface", "Shape").is_empty(),
        "{report}"
    );
}

/// The research smoke tree: a self-closing script before a Vue, Svelte and
/// Astro component's real script, a block closed with `</script >`, and a
/// Vue `lang="tsx"` script with an interface.
#[test]
fn pr3070_the_script_element_smoke_tree() {
    let project = Project::new()
        .file("package.json", "{\"name\":\"app\"}\n")
        .file(
            "src/Self.astro",
            "<script is:inline src=\"/a.js\" />\n<script>\nconst ready = true\n</script>\n",
        )
        .file(
            "src/Self.svelte",
            "<script src=\"/a.js\" />\n<script lang=\"ts\">\nconst ready = true\n</script>\n<div/>\n",
        )
        .file(
            "src/Self.vue",
            "<script src=\"/a.js\" />\n<template><div/></template>\n<script setup lang=\"ts\">\nconst ready = true\n</script>\n",
        )
        .file(
            "src/Spaced.vue",
            "<script setup lang=\"ts\">\nconst ready = true\n</script >\n<template><div/></template>\n",
        )
        .file(
            "src/Tsx.vue",
            "<script setup lang=\"tsx\">\ninterface Props { label: string }\nconst el = <div>{1}</div>\n</script>\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    for (file, line) in [
        ("src/Self.astro", 3),
        ("src/Self.svelte", 3),
        ("src/Self.vue", 4),
        ("src/Spaced.vue", 2),
    ] {
        assert_eq!(errors_of(graph, file), Vec::<String>::new(), "{file}");
        assert_eq!(
            start_lines(graph, file, "ready"),
            [line],
            "{file}\n{report}"
        );
    }
    assert_eq!(errors_of(graph, "src/Tsx.vue"), Vec::<String>::new());
    assert_eq!(start_lines(graph, "src/Tsx.vue", "Props"), [2], "{report}");
    assert_eq!(start_lines(graph, "src/Tsx.vue", "el"), [3], "{report}");
}

/// Upstream `svelte-self-closing-script.test.ts` and the three Astro cases
/// `61776927` (#2989) added to `extraction.test.ts`, through the pipeline.
#[test]
fn pr2989_a_self_closing_script_swallows_nothing_in_svelte_and_astro() {
    let project = Project::new()
        .file("package.json", "{\"name\":\"site\"}\n")
        .file(
            "src/routes/+page.svelte",
            "<svelte:head>\n  <script src=\"/analytics.js\" />\n</svelte:head>\n<p>{formatDate(date)}</p>\n<Header />\n<script>\n  const ready = true;\n</script>\n",
        )
        .file(
            "src/routes/+layout.svelte",
            "<svelte:head>\n  <script src={assetUrl('/analytics.js')} />\n</svelte:head>\n<script>\n  const ready = true;\n</script>\n",
        )
        .file(
            "Page.astro",
            "---\nimport { formatDate } from '../utils/format';\nconst inlineScript = 'window.example = true';\n---\n<script is:inline set:html={inlineScript} />\n<time>{formatDate(new Date())}</time>\n<script>\n  const ready = true;\n  console.log(ready);\n</script>\n",
        )
        .file(
            "Styled.astro",
            "<style is:global />\n<p>{formatDate(date)}</p>\n<style>.a { color: red; }</style>\n",
        )
        .file(
            "Schema.astro",
            "---\nimport { serializeJsonLd } from '../lib/jsonld';\nconst schema = {};\n---\n<script type=\"application/ld+json\" set:html={serializeJsonLd(schema)} />\n<script>\n  const ready = true;\n</script>\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();

    let page = "src/routes/+page.svelte";
    assert_eq!(errors_of(graph, page), Vec::<String>::new());
    assert_eq!(start_lines(graph, page, "ready"), [7], "{report}");
    assert!(has_ref(graph, page, "calls", "formatDate", 4), "{report}");
    assert!(has_ref(graph, page, "references", "Header", 5), "{report}");

    let layout = "src/routes/+layout.svelte";
    assert_eq!(errors_of(graph, layout), Vec::<String>::new());
    assert_eq!(start_lines(graph, layout, "ready"), [5], "{report}");
    assert!(has_ref(graph, layout, "calls", "assetUrl", 2), "{report}");

    assert_eq!(errors_of(graph, "Page.astro"), Vec::<String>::new());
    assert_eq!(start_lines(graph, "Page.astro", "ready"), [8], "{report}");
    assert!(
        has_ref(graph, "Page.astro", "calls", "formatDate", 6),
        "{report}"
    );

    assert!(
        has_ref(graph, "Styled.astro", "calls", "formatDate", 2),
        "{report}"
    );

    assert_eq!(errors_of(graph, "Schema.astro"), Vec::<String>::new());
    assert_eq!(start_lines(graph, "Schema.astro", "ready"), [7], "{report}");
    assert!(
        has_ref(graph, "Schema.astro", "calls", "serializeJsonLd", 5),
        "{report}"
    );
}

/// Upstream `vue-self-closing-script.test.ts` (`de0a4eb3`, #3070), its four
/// components in one tree, through the pipeline.
#[test]
fn pr3070_a_self_closing_vue_script_swallows_nothing() {
    let project = Project::new()
        .file("package.json", PACKAGE_JSON)
        .file(
            "src/components/Page.vue",
            "<template>\n  <p>{{ formatDate(date) }}</p>\n  <Header />\n</template>\n<script src=\"./legacy.js\" />\n<script setup>\nconst ready = true;\nfunction go() { return helper(); }\n</script>\n",
        )
        .file(
            "src/components/First.vue",
            "<script src=\"./legacy.js\" />\n<template>\n  <p>{{ formatDate(date) }}</p>\n  <Header />\n</template>\n<script setup>\nconst ready = true;\n</script>\n",
        )
        .file(
            "src/components/Post.vue",
            "<template>\n  <article>\n    <script type=\"application/ld+json\" :innerHTML=\"toJsonLd(post)\" />\n    <p>{{ formatDate(post.date) }}</p>\n    <Header />\n  </article>\n</template>\n<script setup>\nconst ready = true;\n</script>\n",
        )
        .file(
            "src/components/Spaced.vue",
            "<template>\n  <p>{{ formatDate(date) }}</p>\n</template>\n<script setup>\nconst ready = true;\n</script >\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();

    let page = "src/components/Page.vue";
    assert_eq!(errors_of(graph, page), Vec::<String>::new());
    assert_eq!(start_lines(graph, page, "ready"), [7], "{report}");
    assert_eq!(start_lines(graph, page, "go"), [8], "{report}");
    assert!(has_ref(graph, page, "calls", "helper", 8), "{report}");
    assert!(has_ref(graph, page, "calls", "formatDate", 2), "{report}");
    assert!(has_ref(graph, page, "references", "Header", 3), "{report}");

    let first = "src/components/First.vue";
    assert_eq!(errors_of(graph, first), Vec::<String>::new());
    assert_eq!(start_lines(graph, first, "ready"), [7], "{report}");
    assert!(has_ref(graph, first, "calls", "formatDate", 3), "{report}");
    assert!(has_ref(graph, first, "references", "Header", 4), "{report}");

    let post = "src/components/Post.vue";
    assert_eq!(errors_of(graph, post), Vec::<String>::new());
    assert_eq!(start_lines(graph, post, "ready"), [9], "{report}");
    assert!(has_ref(graph, post, "calls", "toJsonLd", 3), "{report}");
    assert!(has_ref(graph, post, "calls", "formatDate", 4), "{report}");
    assert!(has_ref(graph, post, "references", "Header", 5), "{report}");

    let spaced = "src/components/Spaced.vue";
    assert_eq!(errors_of(graph, spaced), Vec::<String>::new());
    assert_eq!(start_lines(graph, spaced, "ready"), [5], "{report}");
    assert!(has_ref(graph, spaced, "calls", "formatDate", 2), "{report}");
}

/// What a `<script setup>` after a self-closing `<script src=… />`
/// declares stays the component's own: the self-closing tag opens no block,
/// so no other file reaches `helper` by name (KEEP-RUST: upstream's
/// `isSfcPrivate` reads the tag as the opening of a plain, exportable
/// block). A plain `<script>` after one stays reachable.
#[test]
fn a_script_setup_after_a_self_closing_script_stays_private() {
    let project = Project::new()
        .file("package.json", PACKAGE_JSON)
        .file(
            "src/Widget.vue",
            "<script src=\"./legacy.js\" />\n<template><p>hi</p></template>\n<script setup>\nfunction helper() { return 1; }\n</script>\n",
        )
        .file(
            "src/Shared.vue",
            "<script src=\"./legacy.js\" />\n<template><p>hi</p></template>\n<script>\nexport function shared() { return 2; }\n</script>\n",
        )
        .file(
            "src/use.ts",
            "export function run() {\n  return helper() + shared();\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_no_edge!(graph, "function run" => calls => "function helper");
    assert_unresolved!(graph, "function run" => calls => "helper");
    assert_edge!(graph, "function run" => calls => "function shared");
}
