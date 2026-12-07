//! What a Svelte or Vue single-file component's own scripts declare (upstream
//! #2227 `isSfcPrivate`).
//!
//! A Svelte component's instance `<script>` and a Vue SFC's `<script setup>`
//! are private to the component: no other file reaches what they declare by
//! name. A Svelte `<script module>` (`context="module"`), a Vue `<script>`
//! that is not `setup`, and a type a `<script setup>` exports (Vue hoists
//! those) stay reachable.

use std::sync::OnceLock;

use codegraph_core::types::{Node, NodeKind};
use regex::Regex;

use crate::source_facts::SourceFacts;
use crate::types::ResolutionContext;

/// One `<script>` block: its first and last lines (1-based) and whether what
/// it declares can be exported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptBlock {
    pub start: i64,
    pub end: i64,
    pub exported: bool,
}

/// Whether `node`, declared in a `.svelte` or `.vue` file, is the component's
/// own: anything but the component (or file) itself, unless it sits in a
/// block that can export, or is a type a Vue `<script setup>` exports.
pub(crate) fn is_sfc_private(node: &Node, context: &dyn ResolutionContext) -> bool {
    let svelte = node.file_path.ends_with(".svelte");
    if (!svelte && !node.file_path.ends_with(".vue"))
        || matches!(node.kind, NodeKind::Component | NodeKind::File)
    {
        return false;
    }
    let Some(facts) = context.source_facts(&node.file_path) else {
        return false;
    };
    let blocks = facts.sfc_script_blocks(|facts| read_script_blocks(facts, svelte));
    let block = blocks
        .iter()
        .find(|block| block.start <= node.start_line && node.start_line <= block.end);
    if block.is_some_and(|block| block.exported) {
        return false;
    }
    // Vue hoists the types `<script setup>` exports: mealie imports
    // CrudTable.vue's `TableConfig`.
    if !svelte && block.is_some() {
        static EXPORTED_TYPE: OnceLock<Regex> = OnceLock::new();
        let line = usize::try_from(node.start_line)
            .ok()
            .and_then(|line| line.checked_sub(1))
            .and_then(|index| facts.raw_line(index))
            .unwrap_or_default();
        if EXPORTED_TYPE
            .get_or_init(|| {
                Regex::new(r"^\s*export\s+(?:declare\s+)?(?:interface|type|enum)(?-u:\b)")
                    .expect("exported type")
            })
            .is_match(line)
        {
            return false;
        }
    }
    true
}

/// The `<script>` blocks of a component's source, in order: each `<script>`
/// element with a body, read as the extractors and the viewer read it
/// ([`codegraph_extract::embedded::sfc_script_elements_any_case`]), from the
/// line of its opening tag to the line of its closing tag. A self-closing
/// `<script … />` has no body and opens no block (KEEP-RUST: upstream reads
/// lines, and opens a block at one).
pub fn read_script_blocks(facts: &SourceFacts, svelte: bool) -> Vec<ScriptBlock> {
    static MODULE: OnceLock<Regex> = OnceLock::new();
    static SETUP: OnceLock<Regex> = OnceLock::new();
    let module = MODULE.get_or_init(|| {
        Regex::new(r#"(?-u:\b)module(?-u:\b)|context\s*=\s*["']module["']"#).expect("module")
    });
    let setup = SETUP.get_or_init(|| Regex::new(r"(?-u:\b)setup(?-u:\b)").expect("setup"));
    let source = facts.source();
    let mut blocks = Vec::new();
    // Lines are counted forward: the elements come in source order.
    let (mut counted, mut line) = (0usize, 1i64);
    let mut line_at = |offset: usize| {
        line += i64::try_from(source[counted..offset].matches('\n').count()).unwrap_or(i64::MAX);
        counted = offset;
        line
    };
    for element in codegraph_extract::embedded::sfc_script_elements_any_case(source) {
        if element.body.is_none() {
            continue;
        }
        let exported = if svelte {
            module.is_match(element.attrs)
        } else {
            !setup.is_match(element.attrs)
        };
        let start = line_at(element.start);
        // The closing tag's `>` is the element's last byte.
        let end = line_at(element.end - 1);
        blocks.push(ScriptBlock {
            start,
            end,
            exported,
        });
    }
    blocks
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{ScriptBlock, read_script_blocks};
    use crate::source_facts::SourceFacts;

    fn blocks(source: &str, svelte: bool) -> Vec<ScriptBlock> {
        read_script_blocks(&SourceFacts::new(Arc::from(source)), svelte)
    }

    #[test]
    fn svelte_module_scripts_export_and_instance_scripts_do_not() {
        let source = "<script context=\"module\">\n  export const shared = 1;\n</script>\n<script lang=\"ts\">\n  let local = 2;\n</script>\n<SCRIPT module>x</SCRIPT>\n";
        assert_eq!(
            blocks(source, true),
            [
                ScriptBlock {
                    start: 1,
                    end: 3,
                    exported: true
                },
                ScriptBlock {
                    start: 4,
                    end: 6,
                    exported: false
                },
                ScriptBlock {
                    start: 7,
                    end: 7,
                    exported: true
                },
            ]
        );
    }

    #[test]
    fn vue_plain_scripts_export_and_setup_scripts_do_not() {
        let source = "<template><p /></template>\n<script lang=\"ts\">\nexport default {};\n</script>\n<script setup lang=\"ts\">\nconst x = 1;\n</script>\n";
        assert_eq!(
            blocks(source, false),
            [
                ScriptBlock {
                    start: 2,
                    end: 4,
                    exported: true
                },
                ScriptBlock {
                    start: 5,
                    end: 7,
                    exported: false
                },
            ]
        );
    }

    /// A self-closing `<script src=… />` has no body and opens no block, as
    /// the extractors read it: the `<script setup>` after it is the only
    /// block, and private (KEEP-RUST; upstream's line reading opens one).
    #[test]
    fn a_self_closing_vue_script_opens_no_block() {
        let source = "<script src=\"./legacy.js\" />\n<template><p /></template>\n<script setup>\nconst a = 1;\n</script>\n";
        assert_eq!(
            blocks(source, false),
            [ScriptBlock {
                start: 3,
                end: 5,
                exported: false
            }]
        );
    }

    /// The Svelte half: a head script written self-closing leaves the module
    /// script after it exported.
    #[test]
    fn a_self_closing_svelte_script_opens_no_block() {
        let source = "<svelte:head>\n  <script src=\"/a.js\" />\n</svelte:head>\n<script context=\"module\">\n  export const shared = 1;\n</script>\n";
        assert_eq!(
            blocks(source, true),
            [ScriptBlock {
                start: 4,
                end: 6,
                exported: true
            }]
        );
    }
}
