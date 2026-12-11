//! Which definitions a symbol name names for `callers`, `callees` and
//! `impact` (upstream `lookupSymbolNodes`, `src/graph/symbol-lookup.ts`).
//!
//! A bare name keeps the search's exact matches, as before. A Nix option path
//! (`launchd.user.agents`) names the option's declaration and write sites,
//! when Nix nodes answer it. A qualified name, or one holding a lone colon
//! (`my_server:start`, `Account:deposit`, `pkg.mod:main`), goes through the
//! lookup the MCP tools share (`codegraph_graph::symbol_lookup`): the
//! qualified-name matcher over the full-text search's hits and then over the
//! exact-name index of the last part, as written and then with the lone
//! colons read as `::`, so `Format.Price` names `Format::Price` and not
//! `LegacyFormat::Price`, and a Go name may lead with its package. A GDScript
//! `Class.member` whose `Class` is a `class_name` goes before that matcher and
//! names the member in that class's file alone, written `Class.member`. When
//! the matcher names nothing, the exact matches of the search are tried as for
//! a bare name, which keeps a Godot resource path resolving.
//!
//! A Go `package` clause is read only from a file that stays inside the
//! project through its links and keeps the size and mtime it was indexed with
//! (`codegraph_core::containment`, `freshness::stat_matches`). Any other file
//! declares no package, and a package qualifier is judged by its path.

use std::cell::OnceCell;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::Result;
use codegraph_core::containment::{Containment, containment};
use codegraph_core::freshness::stat_matches;
use codegraph_core::project_path::join_within_root;
use codegraph_core::types::Node;
use codegraph_graph::symbol_lookup::{
    GO_PACKAGE_HEAD_BYTES, GoPackages, has_lone_colon, is_qualified_symbol, nix_option_nodes,
    qualified_symbol_matches,
};
use codegraph_store::Store;

/// The definitions a symbol name names, and whether the search found nothing
/// at all for it (the CLI words that case on its own).
pub(crate) struct SymbolTargets {
    pub(crate) nodes: Vec<Node>,
    pub(crate) searched_nothing: bool,
}

/// The definitions `symbol` names in `project`'s index.
pub(crate) fn lookup_symbol_targets(
    store: &Store,
    project: &Path,
    symbol: &str,
) -> Result<SymbolTargets> {
    // A lone colon may write a scope (an Erlang `module:function`, a Lua
    // `Class:method`, a Python `pkg.mod:attr`): the shared lookup reads the
    // name as written, then with its lone colons read as `::`.
    if is_qualified_symbol(symbol) || has_lone_colon(symbol) {
        let nix = nix_option_nodes(store, symbol)?;
        if !nix.is_empty() {
            return Ok(SymbolTargets {
                nodes: nix,
                searched_nothing: false,
            });
        }
        // A GDScript `Class.member` whose `Class` is a `class_name` names the
        // member in that class's file. The shared matcher would also read a
        // folder named for the class as a path qualifier and take a helper
        // script's member of the same name beside it.
        if let Some(nodes) = crate::gdscript_class_member_targets(store, symbol)?
            && store.nodes_by_name(symbol)?.is_empty()
        {
            return Ok(SymbolTargets {
                nodes,
                searched_nothing: false,
            });
        }
        let go_packages = go_packages(store, project);
        let nodes = qualified_symbol_matches(
            store,
            symbol,
            &crate::project_name_tokens(project),
            Some(&go_packages),
        )?;
        if !nodes.is_empty() {
            return Ok(SymbolTargets {
                nodes,
                searched_nothing: false,
            });
        }
    }
    let matches = crate::symbol_matches(store, project, symbol)?;
    Ok(SymbolTargets {
        nodes: crate::exact_or_top_matches(&matches, symbol)
            .into_iter()
            .cloned()
            .collect(),
        searched_nothing: matches.is_empty(),
    })
}

/// The package each Go file of `project` declares, read only from a file
/// proven inside the project and unchanged since it was indexed.
fn go_packages<'a>(store: &'a Store, project: &'a Path) -> GoPackages<'a> {
    let canonical_root: OnceCell<Option<PathBuf>> = OnceCell::new();
    GoPackages::new(move |file_path: &str| {
        let canonical_root = canonical_root
            .get_or_init(|| fs::canonicalize(project).ok())
            .as_deref()?;
        if containment(project, canonical_root, file_path) != Containment::Inside {
            return None;
        }
        let path = join_within_root(project, file_path).ok()?;
        let record = store.file_by_path(file_path).ok()??;
        let metadata = fs::metadata(&path).ok()?;
        if !metadata.is_file() || !stat_matches(&record, &metadata) {
            return None;
        }
        let mut head = Vec::with_capacity(GO_PACKAGE_HEAD_BYTES);
        fs::File::open(&path)
            .ok()?
            .take(GO_PACKAGE_HEAD_BYTES as u64)
            .read_to_end(&mut head)
            .ok()?;
        Some(String::from_utf8_lossy(&head).into_owned())
    })
}
