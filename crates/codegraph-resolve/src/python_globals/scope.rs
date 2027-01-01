//! The imports visible at a Python read. Function and method scopes use
//! the same intervals as global receiver calls. A guard at module scope
//! (`try`, `if`) introduces no local scope.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use codegraph_core::types::{EdgeKind, Language};

use super::{CallGlobals, Lines, file_scan, statement_at};
use crate::import_resolver::extract_import_mappings;
use crate::source_facts::SourceFacts;
use crate::types::{ImportMapping, RefView, ResolutionContext};

#[derive(Default, Debug)]
struct Scope {
    imports: HashMap<String, Arc<Vec<ImportMapping>>>,
    globals: HashSet<String>,
}

impl Scope {
    fn add(&mut self, mapping: ImportMapping) {
        let bindings = self.imports.entry(mapping.local_name.clone()).or_default();
        Arc::make_mut(bindings).push(mapping);
    }
}

/// Per-file facts, including each function's direct imports only. A lookup
/// walks to the nearest function binding the name, then to the module.
#[derive(Debug)]
pub(crate) struct Scopes {
    table: Arc<CallGlobals>,
    module: Scope,
    scopes: Vec<Scope>,
}

impl Scopes {
    fn build(file: &str, facts: &SourceFacts, context: &dyn ResolutionContext) -> Self {
        let table = facts.python_call_globals(|| CallGlobals::build(file, facts, context));
        let mut result = Self {
            scopes: (0..table.spans.len()).map(|_| Scope::default()).collect(),
            table,
            module: Scope::default(),
        };
        let lines = Lines::of(facts);
        let scan = file_scan(facts);
        for i in 0..lines.len() {
            if !scan.statements[i] {
                continue;
            }
            let line = lines.get(i).trim_start();
            if !(line.starts_with("from")
                || line.starts_with("import")
                || line.starts_with("global"))
            {
                continue;
            }
            let owner = result.table.owner(i as i64 + 1);
            let statement = statement_at(&lines, &scan, i);
            let statement = statement.trim_start();
            if let Some(names) = statement.strip_prefix("global")
                && names.starts_with(char::is_whitespace)
                && let Some(id) = owner
            {
                result.scopes[id]
                    .globals
                    .extend(names.split(',').map(|n| n.trim().to_string()));
                continue;
            }
            for mapping in extract_import_mappings(statement, Language::Python) {
                if let Some(id) = owner
                    && !result.scopes[id].globals.contains(&mapping.local_name)
                {
                    result.scopes[id].add(mapping);
                } else {
                    result.module.add(mapping);
                }
            }
        }
        result
    }

    fn imports(&self, name: &str, line: i64) -> Option<&Arc<Vec<ImportMapping>>> {
        let mut scope = self.table.owner(line);
        while let Some(id) = scope {
            let here = &self.scopes[id];
            if here.globals.contains(name) {
                break;
            }
            // Methods close over functions, not the class dictionary.
            if (self.table.spans[id].function || self.table.owner(line) == scope)
                && let Some(mappings) = here.imports.get(name)
            {
                return Some(mappings);
            }
            scope = self.table.spans[id].parent;
        }
        self.module.imports.get(name)
    }
}

fn scopes(file: &str, context: &dyn ResolutionContext) -> Option<Arc<Scopes>> {
    let facts = context.source_facts(file)?;
    let scan = file_scan(&facts);
    Some(Arc::clone(scan.scopes.get_or_init(|| {
        Arc::new(Scopes::build(file, &facts, context))
    })))
}

pub(crate) fn imports_for(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Arc<Vec<ImportMapping>> {
    let imports = context.get_import_mappings_shared(&reference.file_path, reference.language);
    if reference.language != Language::Python || reference.reference_kind == EdgeKind::Imports {
        return imports;
    }
    let head = reference
        .reference_name
        .split('.')
        .next()
        .unwrap_or_default();
    if !imports.iter().any(|imp| imp.local_name == head) {
        return imports;
    }
    let Some(scopes) = scopes(&reference.file_path, context) else {
        return imports;
    };
    scopes
        .imports(head, reference.line)
        .cloned()
        .unwrap_or_default()
}

/// A local import of an optional dependency cannot be proved by the stem
/// of a file in some unrelated package.
pub(crate) fn local_import(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let Some(scopes) = scopes(&reference.file_path, context) else {
        return false;
    };
    let mut scope = scopes.table.owner(reference.line);
    while let Some(id) = scope {
        let here = &scopes.scopes[id];
        if here.globals.contains(name) {
            return false;
        }
        if scopes.table.spans[id].function && here.imports.contains_key(name) {
            return true;
        }
        scope = scopes.table.spans[id].parent;
    }
    false
}
