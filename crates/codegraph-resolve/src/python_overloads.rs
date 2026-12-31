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

#[cfg(test)]
thread_local! {
    /// The steps the readers have taken on this thread ([`step!`]).
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `$n` steps, in a test build only.
macro_rules! step {
    ($n:expr) => {
        #[cfg(test)]
        STEPS.with(|steps| steps.set(steps.get().saturating_add($n)));
    };
}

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
        step!(1);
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
        step!(1);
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
    stub_implementations(&context.get_nodes_in_file_shared(file), facts, || {
        context.get_import_mappings_shared(file, Language::Python)
    })
}

/// [`read_runs`] over one file's `nodes` and source `facts`, its import
/// table read only when the file has a run: one pass over the nodes, a sort
/// of each run, and for each `def` of a run at most [`DECORATOR_REACH`]
/// lines above it and one step.
fn stub_implementations(
    nodes: &[Arc<Node>],
    facts: &SourceFacts,
    imports: impl FnOnce() -> Arc<Vec<ImportMapping>>,
) -> OverloadRuns {
    let runs = runs_of(nodes);
    let mut implementation = HashMap::new();
    if runs.is_empty() {
        return OverloadRuns { implementation };
    }
    let spellings = typing_spellings(&imports());
    let marks = |module: &str, name: &str| {
        if module.is_empty() {
            spellings.bare.contains(name)
        } else {
            name == "overload" && spellings.modules.contains(module)
        }
    };
    for run in runs {
        // Upward from the run's last def, the nearest one below that is no
        // stub: one step a def.
        let mut below: Option<&Arc<Node>> = None;
        for def in run.iter().rev() {
            step!(1);
            if !has_overload_decorator(def, facts, &marks) {
                below = Some(def);
            } else if let Some(implementation_def) = below {
                implementation.insert(def.id.clone(), implementation_def.id.clone());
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

    fn steps() -> usize {
        STEPS.with(std::cell::Cell::get)
    }

    fn reset() {
        STEPS.with(|steps| steps.set(0));
    }

    fn def(name: &str, line: i64) -> Arc<Node> {
        Arc::new(Node {
            id: format!("function:{name}:{line}"),
            kind: NodeKind::Function,
            name: name.to_string(),
            qualified_name: name.to_string(),
            file_path: "lib.py".to_string(),
            language: Language::Python,
            start_line: line,
            end_line: line,
            start_column: 0,
            end_column: 10,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        })
    }

    /// A run of 2,000 stubs of one name, each under 40 lines of decorator
    /// arguments, then the implementation: every stub reaches it, the nodes
    /// are passed once, at most 24 lines are read above each `def`, and each
    /// `def` takes one step to find the implementation below it.
    #[test]
    fn reading_a_run_is_bounded_by_its_defs() {
        const N: usize = 2_000;
        let mut text = String::from("from typing import overload\n");
        let mut nodes = Vec::new();
        let mut line = 1;
        for _ in 0..N {
            text.push_str("@overload\n@register(\n");
            line += 2;
            for arg in 0..40 {
                text.push_str(&format!("    {arg},\n"));
                line += 1;
            }
            text.push_str(")\ndef go(x): ...\n");
            line += 2;
            nodes.push(def("go", line));
        }
        text.push_str("def go(x):\n    return x\n");
        nodes.push(def("go", line + 1));
        let facts = SourceFacts::new(Arc::from(text.as_str()));
        let imports = Arc::new(vec![ImportMapping {
            local_name: "overload".to_string(),
            exported_name: "overload".to_string(),
            source: "typing".to_string(),
            is_default: false,
            is_namespace: false,
        }]);
        reset();
        let runs = stub_implementations(&nodes, &facts, || Arc::clone(&imports));
        let taken = steps();
        assert!(
            taken <= nodes.len() + (N + 1) * (DECORATOR_REACH + 1),
            "{taken} steps"
        );
        // The `@overload` above 41 lines of a decorator's arguments is past
        // the reach: no stub is read, and nothing moves.
        assert!(runs.implementation.is_empty());
        let near: Vec<Arc<Node>> = {
            let mut text = String::from("from typing import overload\n");
            let mut out = Vec::new();
            let mut line = 1;
            for _ in 0..N {
                text.push_str("@overload\ndef go(x): ...\n");
                line += 2;
                out.push(def("go", line));
            }
            text.push_str("def go(x):\n    return x\n");
            out.push(def("go", line + 1));
            let facts = SourceFacts::new(Arc::from(text.as_str()));
            reset();
            let runs = stub_implementations(&out, &facts, || Arc::clone(&imports));
            assert!(
                steps() <= out.len() + (N + 1) * (DECORATOR_REACH + 1),
                "{} steps",
                steps()
            );
            assert_eq!(runs.implementation.len(), N);
            assert!(
                runs.implementation
                    .values()
                    .all(|implementation| *implementation == out[N].id)
            );
            out
        };
        assert_eq!(near.len(), N + 1);
    }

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
