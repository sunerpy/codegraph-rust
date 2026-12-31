//! A reference to a Python `typing.overload` stub (upstream #3349
//! `python-overloads.ts`).
//!
//! A name declared with overloads is a run of `def`s of one name in one
//! scope: `@overload` stubs, whose bodies are `...` and never run, and below
//! them the `def` without the decorator, which every call runs. Each `def` is
//! its own node, so a reference resolved by name, through an import or
//! through a class landed on the first stub, and the implementation, whose
//! body holds the real callees, looked unreferenced.
//!
//! A resolved reference whose target is a stub moves to the first `def` below
//! it in its scope that is no stub, at the seam every strategy's answer
//! passes through, so a call, an import and a method call agree. A stub with
//! nothing below it (a `Protocol`, a module of stubs alone) stays the target.
//! Only typing's and typing_extensions' `overload` declares stubs: another
//! library's (plum's) dispatches between implementations that all run.
//!
//! Python nodes keep no decorators, so they are read from the lines above
//! each `def` of a run, at most [`DECORATOR_REACH`] of them. A file is read
//! once per pass, and only when it declares a name twice in one scope; the
//! answer is a map from each stub to its implementation, so a reference
//! costs one lookup.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use codegraph_core::types::{Language, Node, NodeKind};

use crate::source_facts::SourceFacts;
use crate::types::{ImportMapping, RefView, ResolutionContext, ResolvedRef};

/// The modules whose `overload` marks a stub.
const TYPING: [&str; 2] = ["typing", "typing_extensions"];

/// How many lines above a `def` its decorators may reach: a decorator's
/// arguments can span lines (upstream `DECORATOR_REACH`).
const DECORATOR_REACH: usize = 24;

/// Each stub of a Python file that has an implementation below it, by id, to
/// that implementation's id.
#[derive(Debug, Default)]
pub(crate) struct OverloadRuns {
    implementation: HashMap<String, String>,
}

/// How a file writes an `overload` decorator: the bare names (`overload`,
/// the alias of `from typing import overload as ov`) and the names a module
/// goes by (`typing`, `t` after `import typing as t`).
struct Spellings {
    bare: BTreeSet<String>,
    modules: BTreeSet<String>,
}

/// The spellings of typing's `overload` in a file whose imports are
/// `imports`; a bare `overload` the file imports from another module is that
/// module's, and one no import binds is typing's (`from typing import *`).
fn typing_spellings(imports: &[ImportMapping]) -> Spellings {
    let mut bare = BTreeSet::new();
    let mut modules: BTreeSet<String> = TYPING.iter().map(|module| module.to_string()).collect();
    for mapping in imports {
        let typing = TYPING.contains(&mapping.source.as_str());
        if mapping.is_namespace && typing {
            modules.insert(mapping.local_name.clone());
        } else if !mapping.is_namespace && typing && mapping.exported_name == "overload" {
            bare.insert(mapping.local_name.clone());
        }
    }
    if !imports
        .iter()
        .any(|mapping| mapping.local_name == "overload")
    {
        bare.insert("overload".to_string());
    }
    Spellings { bare, modules }
}

/// The decorator a decorator line starts with, as `(module path, name)`:
/// `@t.overload` is `("t", "overload")`, `@overload(…)` `("", "overload")`.
fn decorator_name(text: &str) -> Option<(String, &str)> {
    let rest = text.strip_prefix('@')?;
    let mut path: Vec<&str> = Vec::new();
    let mut rest = rest.trim_start();
    loop {
        let len = rest
            .char_indices()
            .find(|&(_, ch)| !(ch.is_alphanumeric() || ch == '_'))
            .map_or(rest.len(), |(at, _)| at);
        if len == 0 {
            return None;
        }
        let (word, after) = rest.split_at(len);
        let after = after.trim_start();
        match after.strip_prefix('.') {
            Some(next) => {
                path.push(word);
                rest = next.trim_start();
            }
            None => return Some((path.join("."), word)),
        }
    }
}

/// Whether the decorators above `def` hold an `overload` that `marks`
/// accepts, read upward from the line above the `def`: decorators, and
/// inside a decorator's parentheses the lines of its arguments (a `)` read
/// going up opens such a span, which its `(` closes); blank and comment
/// lines are skipped.
fn has_overload_decorator(
    def: &Node,
    facts: &SourceFacts,
    marks: &dyn Fn(&str, &str) -> bool,
) -> bool {
    let Ok(def_index) = usize::try_from(def.start_line - 1) else {
        return false;
    };
    let mut open: i64 = 0;
    for index in (def_index.saturating_sub(DECORATOR_REACH)..def_index).rev() {
        let Some(line) = facts.raw_line(index) else {
            continue;
        };
        let text = line.trim();
        let closes = text.matches(')').count() as i64;
        let opens = text.matches('(').count() as i64;
        open += closes - opens;
        if open > 0 {
            continue;
        }
        open = 0;
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        if !text.starts_with('@') {
            return false;
        }
        if let Some((module, name)) = decorator_name(text)
            && marks(&module, name)
        {
            return true;
        }
    }
    false
}

/// The runs of `nodes` (one Python file's) that declare a name more than once
/// in one scope: same kind and qualified name, in source order.
fn runs_of(nodes: &[Arc<Node>]) -> Vec<Vec<Arc<Node>>> {
    let mut runs: BTreeMap<(&str, &str), Vec<Arc<Node>>> = BTreeMap::new();
    for node in nodes {
        if matches!(node.kind, NodeKind::Function | NodeKind::Method)
            && node.language == Language::Python
        {
            runs.entry((node.kind.as_str(), node.qualified_name.as_str()))
                .or_default()
                .push(Arc::clone(node));
        }
    }
    runs.into_values()
        .filter(|run| run.len() > 1)
        .map(|mut run| {
            run.sort_by(|a, b| {
                (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
            });
            run
        })
        .collect()
}

fn read_runs(file: &str, facts: &SourceFacts, context: &dyn ResolutionContext) -> OverloadRuns {
    let runs = runs_of(&context.get_nodes_in_file_shared(file));
    let mut implementation = HashMap::new();
    if runs.is_empty() {
        return OverloadRuns { implementation };
    }
    let spellings = typing_spellings(&context.get_import_mappings_shared(file, Language::Python));
    let marks = |module: &str, name: &str| {
        if module.is_empty() {
            spellings.bare.contains(name)
        } else {
            name == "overload" && spellings.modules.contains(module)
        }
    };
    for run in runs {
        let stub: Vec<bool> = run
            .iter()
            .map(|def| has_overload_decorator(def, facts, &marks))
            .collect();
        for (at, def) in run.iter().enumerate() {
            if !stub[at] {
                continue;
            }
            if let Some(below) = (at + 1..run.len()).find(|&below| !stub[below]) {
                implementation.insert(def.id.clone(), run[below].id.clone());
            }
        }
    }
    OverloadRuns { implementation }
}

/// `result`, moved to the implementation when it resolves a Python
/// reference to an `@overload` stub that has one below it in its scope.
pub(crate) fn past_overload_stub(
    result: Option<ResolvedRef>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let mut result = result?;
    if reference.language != Language::Python {
        return Some(result);
    }
    let Some(target) = context.get_node_by_id_shared(&result.target_node_id) else {
        return Some(result);
    };
    if target.language != Language::Python
        || !matches!(target.kind, NodeKind::Function | NodeKind::Method)
    {
        return Some(result);
    }
    let Some(facts) = context.source_facts(&target.file_path) else {
        return Some(result);
    };
    let runs = facts.python_overload_runs(|facts| read_runs(&target.file_path, facts, context));
    if let Some(implementation) = runs.implementation.get(&target.id) {
        result.target_node_id = implementation.clone();
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decorator_names_read_the_module_path_and_the_name() {
        assert_eq!(
            decorator_name("@overload"),
            Some((String::new(), "overload"))
        );
        assert_eq!(
            decorator_name("@t.overload"),
            Some(("t".to_string(), "overload"))
        );
        assert_eq!(
            decorator_name("@ typing . overload(x)"),
            Some(("typing".to_string(), "overload"))
        );
        assert_eq!(
            decorator_name("@register(\"a\","),
            Some((String::new(), "register"))
        );
        assert_eq!(decorator_name("@"), None);
        assert_eq!(decorator_name("@(x)"), None);
    }
}
