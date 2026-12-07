use codegraph_core::node_id::generate_node_id;
use codegraph_core::types::{
    Edge, EdgeKind, ExtractionResult, Language, Node, NodeKind, UnresolvedRef,
};
use regex::Regex;
use std::path::Path;
use std::sync::LazyLock;

/// A `<script>` element's body, as an extractor hands it to the script
/// extractor.
#[derive(Debug, Clone)]
pub struct ScriptBlock {
    pub content: String,
    /// Lines before the body: the body's line 1 is `line_offset + 1`.
    pub line_offset: i64,
    /// The opening tag's attributes.
    pub attrs: String,
}

pub fn empty_result(duration_ms: i64) -> ExtractionResult {
    ExtractionResult {
        nodes: Vec::new(),
        edges: Vec::new(),
        unresolved_references: Vec::new(),
        errors: Vec::new(),
        duration_ms,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn default_node(
    file_path: &str,
    language: Language,
    kind: NodeKind,
    name: String,
    qualified_name: String,
    start_line: i64,
    end_line: i64,
    start_column: i64,
    end_column: i64,
) -> Node {
    Node {
        id: generate_node_id(file_path, kind, &name, start_line.max(1) as u32),
        kind,
        name,
        qualified_name,
        file_path: file_path.to_string(),
        language,
        start_line,
        end_line,
        start_column,
        end_column,
        docstring: None,
        signature: None,
        visibility: None,
        is_exported: false,
        is_async: false,
        is_static: false,
        is_abstract: false,
        decorators: vec![],
        type_parameters: vec![],
        return_type: None,
        updated_at: 0,
    }
}

pub fn component_node(file_path: &str, source: &str, language: Language, suffix: &str) -> Node {
    let lines: Vec<&str> = source.split('\n').collect();
    let file_name = Path::new(file_path)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let component_name = file_name
        .strip_suffix(suffix)
        .unwrap_or(&file_name)
        .to_string();
    let mut node = default_node(
        file_path,
        language,
        NodeKind::Component,
        component_name.clone(),
        format!("{file_path}::{component_name}"),
        1,
        lines.len() as i64,
        0,
        lines.last().map_or(0, |line| line.len()) as i64,
    );
    node.is_exported = true;
    node
}

pub fn file_like_node(file_path: &str, source: &str, language: Language) -> Node {
    let lines: Vec<&str> = source.split('\n').collect();
    default_node(
        file_path,
        language,
        NodeKind::File,
        Path::new(file_path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string(),
        file_path.to_string(),
        1,
        lines.len().max(1) as i64,
        0,
        lines.last().map_or(0, |line| line.len()) as i64,
    )
}

pub fn contains_edge(source: &str, target: &str) -> Edge {
    Edge {
        id: None,
        source: source.to_string(),
        target: target.to_string(),
        kind: EdgeKind::Contains,
        metadata: None,
        line: None,
        col: None,
        provenance: None,
    }
}

pub fn unresolved_ref(
    from_node_id: &str,
    reference_name: String,
    reference_kind: EdgeKind,
    line: i64,
    col: i64,
    file_path: &str,
    language: Language,
) -> UnresolvedRef {
    UnresolvedRef {
        id: None,
        from_node_id: from_node_id.to_string(),
        reference_name,
        reference_kind,
        line,
        col,
        candidates: None,
        file_path: file_path.to_string(),
        language,
        is_function_ref: false,
        reference_subkind: None,
    }
}

/// The shape of a single-file component's `<tag>` element (upstream
/// `SFC_SCRIPT_ELEMENT` and `SFC_SCRIPT_OR_STYLE_ELEMENT`, `sfc-script.ts`):
/// group 1 the opening tag's attributes, which hold no `>`, group 2 the body.
/// A self-closing tag (Astro's `<script is:inline set:html={code} />`, a
/// third-party `<script src="/analytics.js" />`) is matched on its own, with
/// no body: read as an opening tag it ran on to the next element's closing
/// tag (upstream #2989). A body ends at the first closing tag of its own
/// kind, written `</tag>` or with whitespace before the `>`.
fn element_pattern(tag: &str) -> String {
    format!(r"<{tag}(\s[^>]*?)?(?:/>|>(?s:(.*?))</{tag}\s*>)")
}

/// A `<script>` element as the extractors read it, in the case it is
/// written.
static SCRIPT_ELEMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&element_pattern("script")).expect("script element"));

/// The same element in any ASCII case, as the viewer reads it (upstream
/// builds its pattern with the `i` flag).
static SCRIPT_ELEMENT_ANY_CASE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&element_pattern("(?i-u:script)")).expect("script element in any case")
});

/// A `<script>` or `<style>` element, which a template scan skips. The
/// regex crate has no backreference, so each tag is its own branch where
/// upstream's pattern closes on `</\1>`.
static SCRIPT_OR_STYLE_ELEMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        "{}|{}",
        element_pattern("script"),
        element_pattern("style")
    ))
    .expect("script or style element")
});

/// A block's `lang` naming TypeScript (upstream `TS_LANG_ATTR`).
static TS_LANG_ATTR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"lang\s*=\s*["'](ts|typescript)["']"#).expect("ts lang"));

/// A block's `lang` naming TSX (upstream `TSX_LANG_ATTR`).
static TSX_LANG_ATTR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"lang\s*=\s*["']tsx["']"#).expect("tsx lang"));

/// The grammar a `<script>` block of a `host` file is read with, from its
/// opening tag's attributes (upstream `sfcScriptLanguage`): by the Vue and
/// Svelte extractors, and by the viewer's syntax regions, so a component's
/// code is highlighted with the grammar its symbols came from.
///
/// `ts` / `typescript` is TypeScript. A Vue block can also be `tsx`
/// (upstream #2570): TypeScript with JSX, which only the TSX grammar reads;
/// the JavaScript grammar stops at the first type, so a `defineProps<{…}>()`
/// or an `interface` was lost. Svelte has no TSX scripts. Anything else is
/// JavaScript, whose grammar reads JSX (`lang="jsx"`) already. The attribute
/// is read as written, `LANG="TS"` being JavaScript, as upstream reads it.
pub fn sfc_script_language(attrs: &str, host: Language) -> Language {
    if TS_LANG_ATTR.is_match(attrs) {
        Language::TypeScript
    } else if host == Language::Vue && TSX_LANG_ATTR.is_match(attrs) {
        Language::Tsx
    } else {
        Language::JavaScript
    }
}

/// One `<script>` element of a Vue, Svelte or Astro file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SfcScriptElement<'s> {
    /// Byte offset of the element's `<`.
    pub start: usize,
    /// Byte offset just past the element.
    pub end: usize,
    /// The opening tag's attributes, from the whitespace after the tag name;
    /// empty for none.
    pub attrs: &'s str,
    /// The body and the byte offset it starts at, right after the opening
    /// tag's `>`; `None` for a self-closing tag.
    pub body: Option<(usize, &'s str)>,
}

fn script_elements<'s>(
    regex: &'static Regex,
    source: &'s str,
) -> impl Iterator<Item = SfcScriptElement<'s>> {
    regex.captures_iter(source).map(|found| {
        let whole = found.get(0).expect("match");
        SfcScriptElement {
            start: whole.start(),
            end: whole.end(),
            attrs: found.get(1).map_or("", |attrs| attrs.as_str()),
            body: found.get(2).map(|body| (body.start(), body.as_str())),
        }
    })
}

/// The `<script>` elements of a component file, in source order, as the
/// extractors read them.
pub fn sfc_script_elements(source: &str) -> impl Iterator<Item = SfcScriptElement<'_>> {
    script_elements(&SCRIPT_ELEMENT, source)
}

/// [`sfc_script_elements`] with the tag name in any ASCII case.
pub fn sfc_script_elements_any_case(source: &str) -> impl Iterator<Item = SfcScriptElement<'_>> {
    script_elements(&SCRIPT_ELEMENT_ANY_CASE, source)
}

/// The byte ranges of the `<script>` and `<style>` elements with a body
/// (upstream `sfcElementHasBody`): a self-closing tag has none, and its
/// attributes, like `set:html={serializeJsonLd(schema)}`, are template
/// expressions like any other's.
pub(crate) fn sfc_script_or_style_bodies(source: &str) -> impl Iterator<Item = (usize, usize)> {
    SCRIPT_OR_STYLE_ELEMENT
        .find_iter(source)
        .filter(|element| !element.as_str().ends_with("/>"))
        .map(|element| (element.start(), element.end()))
}

/// The lines (0-indexed, inclusive) of each `<script>` and `<style>`
/// element with a body, which a template scan skips (upstream
/// `sfcBlockLineRanges`). A self-closing tag covers nothing.
pub fn sfc_block_line_ranges(source: &str) -> Vec<(usize, usize)> {
    sfc_script_or_style_bodies(source)
        .map(|(start, end)| {
            let start_line = source[..start].matches('\n').count();
            (
                start_line,
                start_line + source[start..end].matches('\n').count(),
            )
        })
        .collect()
}

/// The bodies of a component file's `<script>` elements; a self-closing
/// element has none.
pub fn extract_script_blocks(source: &str) -> Vec<ScriptBlock> {
    sfc_script_elements(source)
        .filter_map(|element| {
            let (body_start, content) = element.body?;
            Some(ScriptBlock {
                content: content.to_string(),
                line_offset: source[..body_start].matches('\n').count() as i64,
                attrs: element.attrs.to_string(),
            })
        })
        .collect()
}

pub fn line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (idx, byte) in source.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

pub fn line_number_for_offset(line_starts: &[usize], offset: usize) -> i64 {
    match line_starts.binary_search(&offset) {
        Ok(idx) => idx as i64 + 1,
        Err(0) => 1,
        Err(idx) => idx as i64,
    }
}

pub fn line_start_for(line_starts: &[usize], line_number: i64) -> usize {
    if line_number <= 0 {
        return 0;
    }
    line_starts
        .get((line_number - 1) as usize)
        .copied()
        .unwrap_or(0)
}

/// A single-file component's own file node (upstream `sfcFileNode`): the
/// whole file, holding the component, with the id every file node has.
pub fn sfc_file_node(file_path: &str, source: &str, language: Language) -> Node {
    let mut node = file_like_node(file_path, source, language);
    node.id = format!("file:{file_path}");
    node.end_column = 0;
    node
}

/// How a component's script block joins it (upstream `ScriptFold`).
pub struct ScriptFold<'a> {
    pub file_path: &'a str,
    pub component_id: &'a str,
    /// Lines before the block: the block's line 1 is `line_offset + 1`.
    pub line_offset: i64,
    pub language: Language,
    /// The block runs once per component instance: Vue `<script setup>`, a
    /// Svelte instance script.
    pub per_instance: bool,
}

/// Fold a script block's extraction into its component (upstream
/// `foldScriptResult`, #2268). The SFC has one file node, holding the
/// component; what the block holds at its top level the component holds,
/// and a nested symbol keeps its own parent. A per-instance block's
/// top-level calls and references, a top-level constant's or variable's
/// initializer's included, are the component's doing; its imports, and
/// everything a module-level block does, stay with the file.
pub fn fold_script_result(
    target: &mut ExtractionResult,
    mut delegated: ExtractionResult,
    fold: &ScriptFold<'_>,
) {
    let block_file = format!("file:{}", fold.file_path);
    let parented: std::collections::HashSet<String> = delegated
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Contains && edge.source != block_file)
        .map(|edge| edge.target.clone())
        .collect();
    let instance_values: std::collections::HashSet<String> = if fold.per_instance {
        delegated
            .nodes
            .iter()
            .filter(|node| matches!(node.kind, NodeKind::Constant | NodeKind::Variable))
            .filter(|node| !parented.contains(&node.id))
            .map(|node| node.id.clone())
            .collect()
    } else {
        std::collections::HashSet::new()
    };
    let runs_as_component = |id: &str| id == block_file || instance_values.contains(id);

    for mut node in delegated.nodes.drain(..) {
        if node.kind == NodeKind::File {
            continue;
        }
        node.start_line += fold.line_offset;
        node.end_line += fold.line_offset;
        node.file_path = fold.file_path.to_string();
        node.language = fold.language;
        if !parented.contains(&node.id) {
            target
                .edges
                .push(contains_edge(fold.component_id, &node.id));
        }
        target.nodes.push(node);
    }

    for mut edge in delegated.edges.drain(..) {
        if edge.kind == EdgeKind::Contains && edge.source == block_file {
            continue;
        }
        if let Some(line) = edge.line.as_mut() {
            *line += fold.line_offset;
        }
        // What a top-level value does is the component's; what it holds stays
        // its own (`const api = { load() {} }` keeps `api::load`).
        if fold.per_instance
            && runs_as_component(&edge.source)
            && !matches!(edge.kind, EdgeKind::Imports | EdgeKind::Contains)
        {
            edge.source = fold.component_id.to_string();
        }
        target.edges.push(edge);
    }

    for mut reference in delegated.unresolved_references.drain(..) {
        reference.line += fold.line_offset;
        reference.file_path = fold.file_path.to_string();
        reference.language = fold.language;
        if fold.per_instance
            && runs_as_component(&reference.from_node_id)
            && matches!(
                reference.reference_kind,
                EdgeKind::Calls | EdgeKind::References | EdgeKind::Instantiates
            )
        {
            reference.from_node_id = fold.component_id.to_string();
        }
        target.unresolved_references.push(reference);
    }

    target.errors.append(&mut delegated.errors);
    target.duration_ms += delegated.duration_ms;
}

#[cfg(test)]
mod tests {
    use codegraph_core::types::Language;

    use super::sfc_script_language;

    #[test]
    fn a_scripts_language_follows_its_lang_attribute_and_its_host() {
        for (attrs, host, language) in [
            (r#" lang="ts""#, Language::Vue, Language::TypeScript),
            (
                r#" setup lang='typescript'"#,
                Language::Svelte,
                Language::TypeScript,
            ),
            (r#" setup lang = "tsx""#, Language::Vue, Language::Tsx),
            (r#" lang="tsx""#, Language::Svelte, Language::JavaScript),
            (r#" lang="tsx""#, Language::Astro, Language::JavaScript),
            (r#" lang="jsx""#, Language::Vue, Language::JavaScript),
            (r#" LANG="TS""#, Language::Vue, Language::JavaScript),
            (r#" lang="TSX""#, Language::Vue, Language::JavaScript),
            ("", Language::Vue, Language::JavaScript),
        ] {
            assert_eq!(
                sfc_script_language(attrs, host),
                language,
                "{attrs} in {host:?}"
            );
        }
    }
}
