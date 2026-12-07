//! Astro (`.astro`) embedded extractor.
//!
//! Ports `upstream extraction/astro-extractor.ts` (upstream 823ffd1c /
//! #768). An `.astro` file has a `---`-fenced TypeScript frontmatter block, a
//! JSX-like template, and optional client `<script>` blocks. Like Vue/Svelte
//! it has no grammar of its own — frontmatter + scripts delegate to the TS
//! extractor (offsets remapped), and the template contributes `{fn(...)}` call
//! refs plus `<Component>` usage refs. The `.astro` file has one file node
//! holding its `component` node (upstream #2268). Astro's framework
//! resolution (`astro:*` imports, the `Astro` global, `src/pages` routing,
//! components named in markup) is the Astro `FrameworkResolver`'s, in
//! `codegraph-resolve`'s `frameworks/astro.rs`, not this extractor's.

use codegraph_core::types::{EdgeKind, ExtractionResult, Language};
use regex::Regex;

use crate::embedded::shared::{
    ScriptFold, component_node, contains_edge, empty_result, fold_script_result, sfc_file_node,
    unresolved_ref,
};

/// Compiler-provided (`<Fragment>`) or `astro:components`-shipped components,
/// not user code (astro-extractor.ts:10).
const ASTRO_BUILTIN_COMPONENTS: &[&str] = &["Fragment", "Code", "Debug"];

pub struct AstroExtractor<'a> {
    file_path: &'a str,
    source: &'a str,
}

impl<'a> AstroExtractor<'a> {
    pub fn new(file_path: &'a str, source: &'a str) -> Self {
        Self { file_path, source }
    }

    pub fn extract(self) -> ExtractionResult {
        let start = std::time::Instant::now();
        let mut result = empty_result(0);
        // The file, holding the component the .astro file is (upstream #2268).
        let file_node = sfc_file_node(self.file_path, self.source, Language::Astro);
        let component = component_node(self.file_path, self.source, Language::Astro, ".astro");
        let component_id = component.id.clone();
        result
            .edges
            .push(contains_edge(&file_node.id, &component_id));
        result.nodes.push(file_node);
        result.nodes.push(component);

        let frontmatter = self.extract_frontmatter();
        let scripts = self.extract_script_blocks();
        let blocks = frontmatter
            .iter()
            .map(|fm| (fm.content.as_str(), fm.start_line))
            .chain(
                scripts
                    .iter()
                    .map(|block| (block.content.as_str(), block.start_line)),
            )
            .collect::<Vec<_>>();
        for (content, line_offset) in blocks {
            let delegated =
                crate::engine::extract_source(self.file_path, content, Some(Language::TypeScript));
            // Frontmatter runs on every render of the component, and a
            // `<script>` is the page's own client code: both are the
            // component's doing.
            fold_script_result(
                &mut result,
                delegated,
                &ScriptFold {
                    file_path: self.file_path,
                    component_id: &component_id,
                    line_offset,
                    language: Language::Astro,
                    per_instance: true,
                },
            );
        }

        let covered = self.covered_ranges(frontmatter.as_ref());
        self.extract_template_calls(&mut result, &component_id, &covered);
        self.extract_template_components(&mut result, &component_id, &covered);

        result.duration_ms += start.elapsed().as_millis() as i64;
        result
    }

    /// Frontmatter is the content between the opening `---` fence (the first
    /// non-blank line) and the closing `---` fence. An unclosed fence yields
    /// none. Ports `extractFrontmatter` (astro-extractor.ts:123-152).
    fn extract_frontmatter(&self) -> Option<Frontmatter> {
        let lines: Vec<&str> = self.source.split('\n').collect();
        let mut open_idx = None;
        for (i, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed == "---" {
                open_idx = Some(i);
            }
            break;
        }
        let open_idx = open_idx?;
        let close_idx = (open_idx + 1..lines.len()).find(|&i| lines[i].trim() == "---")?;
        Some(Frontmatter {
            content: lines[open_idx + 1..close_idx].join("\n"),
            // 0-indexed content start; merge offset is added to delegated
            // (1-based) lines, so the upstream `startLine = openIdx + 1`.
            start_line: (open_idx + 1) as i64,
            open_idx,
            close_idx,
        })
    }

    /// `<script>` block contents + their 0-indexed content start line. Ports
    /// `extractScriptBlocks` (astro-extractor.ts:157-180).
    fn extract_script_blocks(&self) -> Vec<ScriptBlock> {
        static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let re = RE.get_or_init(|| {
            Regex::new(r"(?s)<script(\s[^>]*)?>(.*?)</script>").expect("astro script regex")
        });
        let mut blocks = Vec::new();
        for m in re.captures_iter(self.source) {
            let whole = m.get(0).unwrap();
            let content = m.get(2).map(|c| c.as_str().to_string()).unwrap_or_default();
            let before = &self.source[..whole.start()];
            let script_tag_line = before.matches('\n').count();
            let opening_tag = &whole.as_str()[..whole.as_str().find('>').map_or(0, |i| i + 1)];
            let opening_tag_lines = opening_tag.matches('\n').count();
            blocks.push(ScriptBlock {
                content,
                start_line: (script_tag_line + opening_tag_lines) as i64,
            });
        }
        blocks
    }

    /// 0-indexed inclusive line ranges the template scan skips: frontmatter +
    /// `<script>`/`<style>` blocks. Ports `getCoveredRanges` (astro-extractor.ts:255-265).
    fn covered_ranges(&self, frontmatter: Option<&Frontmatter>) -> Vec<(usize, usize)> {
        let mut covered = Vec::new();
        if let Some(fm) = frontmatter {
            covered.push((fm.open_idx, fm.close_idx));
        }
        static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let re = RE.get_or_init(|| {
            Regex::new(r"(?s)<(script|style)(\s[^>]*)?>.*?</(script|style)>")
                .expect("astro tag regex")
        });
        for m in re.captures_iter(self.source) {
            let whole = m.get(0).unwrap();
            let start_line = self.source[..whole.start()].matches('\n').count();
            let end_line = start_line + whole.as_str().matches('\n').count();
            covered.push((start_line, end_line));
        }
        covered
    }

    /// Function calls in template expressions (`{fn(...)}`). Ports
    /// `extractTemplateCalls` (astro-extractor.ts:278-326).
    fn extract_template_calls(
        &self,
        result: &mut ExtractionResult,
        component_id: &str,
        covered: &[(usize, usize)],
    ) {
        static EXPR_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        static OPEN_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        static CALL_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let expr_re = EXPR_RE.get_or_init(|| Regex::new(r"\{([^}/][^}]*)\}").unwrap());
        let open_re = OPEN_RE.get_or_init(|| Regex::new(r"\{([^}/][^}]*)$").unwrap());
        let call_re = CALL_RE.get_or_init(|| Regex::new(r"\b([a-zA-Z_$][\w$.]*)\s*\(").unwrap());

        for (line_idx, line) in self.source.split('\n').enumerate() {
            if covered.iter().any(|&(s, e)| line_idx >= s && line_idx <= e) {
                continue;
            }
            let mut exprs: Vec<(String, usize)> = Vec::new();
            for cap in expr_re.captures_iter(line) {
                if let Some(g) = cap.get(1) {
                    exprs.push((g.as_str().to_string(), cap.get(0).unwrap().start()));
                }
            }
            let stripped = expr_re.replace_all(line, "");
            if let Some(cap) = open_re.captures(&stripped) {
                if let Some(g) = cap.get(1) {
                    exprs.push((g.as_str().to_string(), line.rfind('{').unwrap_or(0)));
                }
            }
            for (text, offset) in exprs {
                for call in call_re.captures_iter(&text) {
                    let Some(name) = call.get(1).map(|m| m.as_str()) else {
                        continue;
                    };
                    if matches!(name, "if" | "await" | "function") {
                        continue;
                    }
                    result.unresolved_references.push(unresolved_ref(
                        component_id,
                        name.to_string(),
                        EdgeKind::Calls,
                        line_idx as i64 + 1,
                        offset as i64 + call.get(0).unwrap().start() as i64,
                        self.file_path,
                        Language::Astro,
                    ));
                }
            }
        }
    }

    /// PascalCase `<Component>` usage refs. Ports `extractTemplateComponents`
    /// (astro-extractor.ts:340-365).
    fn extract_template_components(
        &self,
        result: &mut ExtractionResult,
        component_id: &str,
        covered: &[(usize, usize)],
    ) {
        static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let re = RE.get_or_init(|| Regex::new(r"<([A-Z][a-zA-Z0-9_$]*)\b").unwrap());
        for (line_idx, line) in self.source.split('\n').enumerate() {
            if covered.iter().any(|&(s, e)| line_idx >= s && line_idx <= e) {
                continue;
            }
            for cap in re.captures_iter(line) {
                let name = cap.get(1).unwrap().as_str();
                if ASTRO_BUILTIN_COMPONENTS.contains(&name) {
                    continue;
                }
                result.unresolved_references.push(unresolved_ref(
                    component_id,
                    name.to_string(),
                    EdgeKind::References,
                    line_idx as i64 + 1,
                    cap.get(0).unwrap().start() as i64 + 1,
                    self.file_path,
                    Language::Astro,
                ));
            }
        }
    }
}

struct Frontmatter {
    content: String,
    start_line: i64,
    open_idx: usize,
    close_idx: usize,
}

struct ScriptBlock {
    content: String,
    start_line: i64,
}

#[cfg(test)]
mod tests {
    use codegraph_core::types::{EdgeKind, ExtractionResult};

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

    fn calls(result: &ExtractionResult, name: &str, line: i64) -> bool {
        result.unresolved_references.iter().any(|reference| {
            reference.reference_kind == EdgeKind::Calls
                && reference.reference_name == name
                && reference.line == line
        })
    }

    /// Upstream `extraction.test.ts`, "should not let a self-closing
    /// <script /> swallow the next script (#2989)" (`61776927`).
    #[test]
    fn a_self_closing_script_does_not_swallow_the_next_script() {
        let result = extract(
            "Page.astro",
            "---\nimport { formatDate } from '../utils/format';\nconst inlineScript = 'window.example = true';\n---\n<script is:inline set:html={inlineScript} />\n<time>{formatDate(new Date())}</time>\n<script>\n  const ready = true;\n  console.log(ready);\n</script>\n",
        );
        assert_eq!(result.errors, Vec::<String>::new());
        assert_eq!(start_line(&result, "ready"), Some(8));
        // The markup between the two scripts is still scanned.
        assert!(calls(&result, "formatDate", 6));
    }

    /// Upstream `extraction.test.ts`, "should not let a self-closing <style />
    /// hide the markup after it (#2989)".
    #[test]
    fn a_self_closing_style_does_not_hide_the_markup_after_it() {
        let result = extract(
            "Styled.astro",
            "<style is:global />\n<p>{formatDate(date)}</p>\n<style>.a { color: red; }</style>\n",
        );
        assert!(calls(&result, "formatDate", 2));
    }

    /// Upstream `extraction.test.ts`, "still reads a call in a self-closing
    /// <script />'s attributes (#2989)": `set:html={…}` runs when the page
    /// renders, like any attribute expression.
    #[test]
    fn a_call_in_a_self_closing_scripts_attributes_is_read() {
        let result = extract(
            "Schema.astro",
            "---\nimport { serializeJsonLd } from '../lib/jsonld';\nconst schema = {};\n---\n<script type=\"application/ld+json\" set:html={serializeJsonLd(schema)} />\n<script>\n  const ready = true;\n</script>\n",
        );
        assert_eq!(result.errors, Vec::<String>::new());
        assert_eq!(start_line(&result, "ready"), Some(7));
        assert!(calls(&result, "serializeJsonLd", 5));
    }

    /// A `<script>` closed with a space, `</script >`, ends there, as the
    /// shared script element reads it (upstream `de0a4eb3`).
    #[test]
    fn a_script_ends_at_a_closing_tag_written_with_a_space() {
        let result = extract(
            "Spaced.astro",
            "<script>\n  const ready = true;\n</script >\n<p>{formatDate(date)}</p>\n",
        );
        assert_eq!(start_line(&result, "ready"), Some(2));
        assert!(calls(&result, "formatDate", 4));
    }
}
