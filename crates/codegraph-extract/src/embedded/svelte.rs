use std::sync::LazyLock;

use codegraph_core::types::{EdgeKind, ExtractionResult, Language, NodeKind};
use regex::Regex;

use crate::embedded::shared::{
    ScriptFold, component_node, contains_edge, empty_result, extract_script_blocks,
    fold_script_result, sfc_block_line_ranges, sfc_file_node, sfc_script_language, unresolved_ref,
};

const SVELTE_RUNES: &[&str] = &[
    "$props",
    "$state",
    "$derived",
    "$effect",
    "$bindable",
    "$inspect",
    "$host",
    "$snippet",
];

/// Svelte 4's `context="module"`, Svelte 5's bare `module` attribute.
static MODULE_ATTR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"context\s*=\s*["']module["']|(?:^|\s)module(?:[\s=]|$)"#).expect("module attr")
});

/// A template expression, `{…}`, but not Svelte's block syntax (`{#if}`,
/// `{:else}`, `{/if}`, `{@html}`).
static TEMPLATE_EXPR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{([^}#/:@][^}]*)\}").expect("template expression"));

/// A call's callee in a template expression.
static CALL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b([a-zA-Z_$][\w$.]*)\s*\(").expect("call"));

/// A PascalCase opening or self-closing tag.
static COMPONENT_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<([A-Z][a-zA-Z0-9_$]*)\b").expect("component tag"));

pub struct SvelteExtractor<'a> {
    file_path: &'a str,
    source: &'a str,
}

impl<'a> SvelteExtractor<'a> {
    pub fn new(file_path: &'a str, source: &'a str) -> Self {
        Self { file_path, source }
    }

    pub fn extract(self) -> ExtractionResult {
        let start = std::time::Instant::now();
        let mut result = empty_result(0);
        // The SFC's one file node holds the component (upstream #2268).
        let file_node = sfc_file_node(self.file_path, self.source, Language::Svelte);
        let component = component_node(self.file_path, self.source, Language::Svelte, ".svelte");
        let component_id = component.id.clone();
        result
            .edges
            .push(contains_edge(&file_node.id, &component_id));
        result.nodes.push(file_node);
        result.nodes.push(component);

        for block in extract_script_blocks(self.source) {
            let is_module = MODULE_ATTR.is_match(&block.attrs);
            // TypeScript or JavaScript: Svelte has no TSX scripts.
            let language = sfc_script_language(&block.attrs, Language::Svelte);
            let delegated =
                crate::engine::extract_source(self.file_path, &block.content, Some(language));
            // An instance script runs per component instance; a module script
            // runs once, as the file.
            fold_script_result(
                &mut result,
                delegated,
                &ScriptFold {
                    file_path: self.file_path,
                    component_id: &component_id,
                    line_offset: block.line_offset,
                    language: Language::Svelte,
                    per_instance: !is_module,
                },
            );
        }

        self.extract_template_calls(&mut result, &component_id);
        self.extract_template_components(&mut result, &component_id);
        result
            .unresolved_references
            .retain(|reference| !SVELTE_RUNES.contains(&reference.reference_name.as_str()));
        result.duration_ms += start.elapsed().as_millis() as i64;
        result
    }

    fn extract_template_calls(&self, result: &mut ExtractionResult, component_id: &str) {
        // A self-closing `<script … />` covers nothing: its attributes
        // (`src={assetUrl('/analytics.js')}`) are template expressions.
        let covered = sfc_block_line_ranges(self.source);

        for (line_idx, line) in self.source.split('\n').enumerate() {
            if covered
                .iter()
                .any(|&(start, end)| line_idx >= start && line_idx <= end)
            {
                continue;
            }
            for expr in TEMPLATE_EXPR.captures_iter(line) {
                let Some(expr_match) = expr.get(1) else {
                    continue;
                };
                for call in CALL.captures_iter(expr_match.as_str()) {
                    let Some(name) = call.get(1).map(|m| m.as_str()) else {
                        continue;
                    };
                    if SVELTE_RUNES.contains(&name)
                        || matches!(name, "if" | "else" | "each" | "await")
                    {
                        continue;
                    }
                    result.unresolved_references.push(unresolved_ref(
                        component_id,
                        name.to_string(),
                        EdgeKind::Calls,
                        line_idx as i64 + 1,
                        expr_match.start() as i64 + call.get(1).unwrap().start() as i64,
                        self.file_path,
                        Language::Svelte,
                    ));
                }
            }
        }
    }

    fn extract_template_components(&self, result: &mut ExtractionResult, component_id: &str) {
        let covered = sfc_block_line_ranges(self.source);
        for (line_idx, line) in self.source.split('\n').enumerate() {
            if covered
                .iter()
                .any(|&(start, end)| line_idx >= start && line_idx <= end)
            {
                continue;
            }
            for cap in COMPONENT_TAG.captures_iter(line) {
                let name = cap.get(1).unwrap().as_str().to_string();
                result.unresolved_references.push(unresolved_ref(
                    component_id,
                    name,
                    EdgeKind::References,
                    line_idx as i64 + 1,
                    cap.get(0).unwrap().start() as i64 + 1,
                    self.file_path,
                    Language::Svelte,
                ));
            }
        }
    }
}

#[allow(dead_code)]
fn _assert_node_kind_component_available(kind: NodeKind) -> bool {
    kind == NodeKind::Component
}

#[cfg(test)]
mod tests {
    use codegraph_core::types::{EdgeKind, ExtractionResult, NodeKind};

    fn extract(file_path: &str, source: &str) -> ExtractionResult {
        crate::engine::extract_source(file_path, source, None)
    }

    fn start_line(result: &ExtractionResult, name: &str) -> Option<i64> {
        result
            .nodes
            .iter()
            .find(|node| node.name == name)
            .map(|node| node.start_line)
    }

    fn has_ref(result: &ExtractionResult, kind: EdgeKind, name: &str, line: i64) -> bool {
        result.unresolved_references.iter().any(|reference| {
            reference.reference_kind == kind
                && reference.reference_name == name
                && reference.line == line
        })
    }

    /// Upstream `svelte-self-closing-script.test.ts` (`61776927`, #2989): a
    /// third-party `<script src=… />` in `<svelte:head>` has no body, and the
    /// component's script after it is read on its own.
    #[test]
    fn a_self_closing_script_does_not_swallow_the_component_script_after_it() {
        let result = extract(
            "src/routes/+page.svelte",
            "<svelte:head>\n  <script src=\"/analytics.js\" />\n</svelte:head>\n<p>{formatDate(date)}</p>\n<Header />\n<script>\n  const ready = true;\n</script>\n",
        );
        assert_eq!(result.errors, Vec::<String>::new());
        assert_eq!(start_line(&result, "ready"), Some(7));
        // The markup between the two tags is still scanned.
        assert!(has_ref(&result, EdgeKind::Calls, "formatDate", 4));
        assert!(has_ref(&result, EdgeKind::References, "Header", 5));
    }

    /// Upstream `svelte-self-closing-script.test.ts`: a self-closing tag has
    /// no body for the template scan to skip, so a call in its attributes is
    /// read.
    #[test]
    fn a_call_in_a_self_closing_scripts_attributes_is_read() {
        let result = extract(
            "src/routes/+layout.svelte",
            "<svelte:head>\n  <script src={assetUrl('/analytics.js')} />\n</svelte:head>\n<script>\n  const ready = true;\n</script>\n",
        );
        assert_eq!(result.errors, Vec::<String>::new());
        assert_eq!(start_line(&result, "ready"), Some(5));
        assert!(has_ref(&result, EdgeKind::Calls, "assetUrl", 2));
    }

    /// A self-closing `<style />` covers nothing: the markup after it keeps
    /// its calls.
    #[test]
    fn a_self_closing_style_does_not_hide_the_markup_after_it() {
        let result = extract(
            "src/Styled.svelte",
            "<style global />\n<p>{formatDate(date)}</p>\n<style>p { color: red; }</style>\n",
        );
        assert!(has_ref(&result, EdgeKind::Calls, "formatDate", 2));
    }

    /// Svelte has no TSX scripts (upstream `sfcScriptLanguage`): a
    /// `lang="tsx"` block is JavaScript, which reads no interface.
    #[test]
    fn a_tsx_script_is_javascript() {
        let result = extract(
            "src/Tsx.svelte",
            "<script lang=\"tsx\">\n  interface Shape { n: number }\n  let x = 1;\n</script>\n",
        );
        assert!(
            !result
                .nodes
                .iter()
                .any(|node| node.kind == NodeKind::Interface && node.name == "Shape")
        );
    }

    /// The `lang` attribute is read as written: `LANG="TS"` is JavaScript.
    #[test]
    fn an_uppercase_lang_attribute_is_javascript() {
        let result = extract(
            "src/Upper.svelte",
            "<script LANG=\"TS\">\n  interface Shape { n: number }\n</script>\n",
        );
        assert!(
            !result
                .nodes
                .iter()
                .any(|node| node.kind == NodeKind::Interface && node.name == "Shape")
        );
    }
}
