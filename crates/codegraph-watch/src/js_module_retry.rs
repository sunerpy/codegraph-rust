//! The failed JS-family imports a sync that adds files resolves again where
//! they are written (upstream #2528's `getFailedScopedImports` and
//! `getFailedFolderImports`).
//!
//! A failed import waits for a file under the keys an added file can be
//! imported as ([`codegraph_store::import_path_keys`]): its name, its stem
//! and its folder's. Two shapes never meet those keys. A scoped package
//! (`@acme/common`) that a `tsconfig` path or a workspace member maps to a
//! project file names it under another name than its last segment
//! (`packages/common/src/index.ts`). An import of the importing file's own
//! folder or the one above (`.`, `..`) names a folder only through where it
//! is written, and so does a Python module written relative to the
//! importer's package (`...`, `.models`), whose stem key a crowded tail
//! would skip. So each such import is resolved again over the store the
//! sync has written, and its file goes down the whole-file lane when it now
//! names one of the files the sync added, as a fresh index binds it.
//!
//! Cost: one scan of the failed imports of these shapes, and one resolution
//! per distinct name, importing directory and language, since the import
//! resolver reads an import's file only through its directory (the nearest
//! config, the manifests above it). Both are linear in those rows; no
//! ceiling leaves a matching row out (memory `name-tail-retry-ceiling`).

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use codegraph_core::types::{EdgeKind, Language};
use codegraph_resolve::ResolutionContext;
use codegraph_resolve::import_resolver::{
    extract_import_mappings, find_python_module_file, resolve_import_path,
};
use codegraph_store::Store;

#[cfg(test)]
thread_local! {
    /// The steps the root-module retry has taken on this thread ([`step!`]).
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `$n` steps of the root-module retry, in a test build only.
macro_rules! step {
    ($n:expr) => {
        #[cfg(test)]
        STEPS.with(|steps| steps.set(steps.get().saturating_add($n)));
    };
}

/// The steps counted on this thread since the last call, which resets them.
#[cfg(test)]
pub(crate) fn take_steps() -> usize {
    STEPS.with(|steps| steps.replace(0))
}

/// The files holding a failed scoped-package or folder import that now
/// resolves to one of `added`, the files a sync added (or whose file node
/// came back), in path order.
pub(crate) fn js_module_retry_files(
    store: &Store,
    context: &dyn ResolutionContext,
    added: &BTreeSet<&str>,
) -> Result<BTreeSet<String>> {
    let mut files = BTreeSet::new();
    if added.is_empty() {
        return Ok(files);
    }
    // name, importing directory, language -> the language and the files
    // written there.
    let mut groups: BTreeMap<(String, String, &'static str), (Language, Vec<String>)> =
        BTreeMap::new();
    for (name, file, language) in store.failed_js_module_imports()? {
        let dir = file.rsplit_once('/').map_or("", |(dir, _)| dir).to_string();
        groups
            .entry((name, dir, language.as_str()))
            .or_insert_with(|| (language, Vec::new()))
            .1
            .push(file);
    }
    for ((name, _, _), (language, written)) in groups {
        let Some(representative) = written.first() else {
            continue;
        };
        let Some(target) = resolve_import_path(&name, representative, language, context) else {
            continue;
        };
        // An import that names its own file binds nothing (`.` in the
        // folder's index), in whichever file of the group it is.
        if added.contains(target.as_str()) {
            files.extend(written.into_iter().filter(|file| *file != target));
        }
    }
    Ok(files)
}

/// The files holding a name a Python from-import binds under an
/// alias (`from . import helpers as h`, `from lib.sub import thing as tt`)
/// whose submodule, the statement's module and the name it imports, is now
/// one of `added`: the alias is no key of the added file, at any count.
/// Even a resolved alias can move from a star import to the new file.
/// Filter by the exported name before resolving each submodule per directory.
pub(crate) fn python_aliased_submodule_files(
    store: &Store,
    context: &dyn ResolutionContext,
    added: &BTreeSet<&str>,
    path_keys: &[String],
) -> Result<BTreeSet<String>> {
    let mut files = BTreeSet::new();
    if !added.iter().any(|path| path.ends_with(".py")) {
        return Ok(files);
    }
    // submodule, importing directory -> the files written there.
    let mut groups: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for (file, statement) in store.python_aliased_imports()? {
        for mapping in extract_import_mappings(&statement, Language::Python) {
            if mapping.local_name == mapping.exported_name
                || path_keys.binary_search(&mapping.exported_name).is_err()
            {
                continue;
            }
            let dot = if mapping.source.ends_with('.') {
                ""
            } else {
                "."
            };
            let submodule = format!("{}{dot}{}", mapping.source, mapping.exported_name);
            let dir = file.rsplit_once('/').map_or("", |(dir, _)| dir).to_string();
            groups
                .entry((submodule, dir))
                .or_default()
                .push(file.clone());
        }
    }
    for ((submodule, _), written) in groups {
        let Some(representative) = written.first() else {
            continue;
        };
        let target = resolve_import_path(&submodule, representative, Language::Python, context)
            .or_else(|| find_python_module_file(&submodule, context, ""));
        if let Some(target) = target
            && added.contains(target.as_str())
        {
            files.extend(written.into_iter().filter(|file| *file != target));
        }
    }
    Ok(files)
}

/// The files holding a failed undotted Python import of a module that is
/// now one of `added` at the project root (`config.py`,
/// `config/__init__.py`): `from config import DEBUG`, `import config as
/// cfg`, `import config`, whose module only the root's direct path answers,
/// at any count. One lookup of the failed references by those names, and
/// one step a name and a row.
pub(crate) fn python_root_module_files(
    store: &Store,
    added: &BTreeSet<&str>,
) -> Result<BTreeSet<String>> {
    let names: Vec<String> = added
        .iter()
        .filter_map(|path| {
            path.strip_suffix("/__init__.py")
                .or_else(|| path.strip_suffix(".py"))
        })
        .filter(|module| !module.is_empty() && !module.contains('/'))
        .map(str::to_string)
        .collect();
    step!(names.len());
    let mut files = BTreeSet::new();
    for parked in store.unresolved_refs_by_names(&names)? {
        step!(1);
        if parked.language == Language::Python && parked.reference_kind == EdgeKind::Imports {
            files.insert(parked.file_path);
        }
    }
    Ok(files)
}
