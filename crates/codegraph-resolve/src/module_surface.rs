//! A JavaScript-family module's surface: what other files read from its own
//! text when they resolve against it, which no node records (W4a-F3).
//!
//! Import resolution reads a module's re-exports and export aliases (as
//! `get_re_exports` reads a barrel), its CommonJS default (`module.exports =
//! …`), whether it has an `export default` statement and what each one
//! declares or names; React reads the
//! binding each of its own exports names and the import that binding is or
//! holds (`import Sidebar from './App'; export default Sidebar`). Name
//! matching reads the names its export lists give and whether it is a
//! sealed module (upstream #2162), and a component's `<script>` blocks
//! (upstream #2227).
//! The text is gone once the file changes on disk, so an index keeps a digest
//! of the surface per file in `project_metadata`, with the specifiers the
//! module forwards and what they resolved to: a sync that sees the digest
//! move refreshes the files that resolve through the module, and the barrels
//! that forward a changed module are found from the rows alone.

use std::fmt::Write as _;
use std::sync::Arc;

use codegraph_core::node_id::hash_content;
use codegraph_core::types::{Language, Node};
use serde::{Deserialize, Serialize};

use crate::import_resolver::{self, CommonJsDefault};
use crate::source_facts::SourceFacts;
use crate::types::{ReExport, ResolutionContext};

/// `project_metadata` key prefix of a file's surface row.
pub const ROW_KEY_PREFIX: &str = "js_module_surface:";
/// `project_metadata` key holding the row format every row of the index was
/// written in. An index without it (built before the rows existed) holds no
/// rows to trust.
pub const VERSION_KEY: &str = "js_module_surface_version";
/// The row format this build writes. 2: `targets` is the union over the
/// JavaScript-family resolution languages (W4a-F4). 3: the digest covers the
/// bindings a module's own exports name and the imports they forward, which
/// are among the sources (W7-09e). 4: the digest covers a namespace import
/// the module exports by clause (`import * as z from './x'; export { z }`),
/// whose specifier is among the sources (upstream #2951), and what each of
/// the module's `export default` statements declares or names. 5: the
/// digest covers where the namespace and module blocks of a module with a
/// default name are. 6: in their place, whether each declaration of a name
/// the default is bound to binds it for the module (a function, a block or
/// a function expression around it decides), in order.
pub const VERSION: &str = "6";

/// The canonical encoding of the default surface: an ES module none of whose
/// text another file's resolution reads. No row records it.
const DEFAULT_CANONICAL: &str = "surface/1\n";

/// The `project_metadata` key of `file_path`'s row.
pub fn row_key(file_path: &str) -> String {
    format!("{ROW_KEY_PREFIX}{file_path}")
}

/// A module's surface as computed from its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleSurface {
    /// The sha256 of the canonical encoding of every fact.
    pub digest: String,
    /// The specifiers it forwards (`export * from`, `export * as … from`,
    /// `export { … } from`, `module.exports = require(…)`, an import one of
    /// its own exports names or holds), in order of first appearance.
    pub sources: Vec<String>,
    /// The names its default export can be bound to, each once, in order of
    /// first appearance ([`DefaultName`]).
    pub defaults: Vec<DefaultName>,
    /// What each declaration of a name it binds its default to by a binding
    /// is ([`BindingReading`]): the digest covers whether each binds.
    bindings: Vec<BindingReading>,
}

/// A name a module's default export is bound to by a binding, with what
/// each declaration of it is ([`crate::js_call_scope::module_declarations`],
/// `None` for a file the readers don't read): read at the module's top
/// level for `export default X` and `export { X as default }`, and where
/// the statement is written for `module.exports = X`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BindingReading {
    name: String,
    declarations: Option<Vec<crate::js_call_scope::ModuleDeclaration>>,
}

/// A name a module's default export is bound to by its own text: what an
/// `export default` statement declares or names, the local `export { X as
/// default }` or `export default X` exports, or the binding `module.exports
/// = X` sets. The digest records the name, not the declaration it names,
/// whose kind decides whether it is the default
/// ([`import_resolver::may_be_named_default`]): an interface `X` that
/// becomes a class `X` leaves the digest as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultName {
    pub name: String,
    /// Written by the statement (`export default function X`): only a
    /// function, class or component can be it.
    pub declared: bool,
}

impl ModuleSurface {
    /// For each of [`Self::defaults`], whether a node of `nodes`, the file's,
    /// can be it, of any kind resolution takes for it. A sync that changes
    /// the file compares the answers before and after the change: when they
    /// differ, the default an importer reaches through the module can have
    /// come or gone though the digest held.
    pub fn default_answers(&self, nodes: &[Node]) -> Vec<bool> {
        self.defaults
            .iter()
            .map(|default| {
                nodes.iter().any(|node| {
                    node.name == default.name
                        && if default.declared {
                            import_resolver::may_be_declared_default(node.kind)
                        } else {
                            import_resolver::may_be_named_default(node.kind)
                        }
                })
            })
            .collect()
    }

    /// For each name the module binds its default to by a binding, whether a
    /// node of `nodes`, the file's, can be it where an export clause hands
    /// the default on: a node of the name that starts where a declaration
    /// that binds it for the module starts (`import_resolver::
    /// is_module_binding`, read against the file's text after the change).
    pub fn module_binding_answers(&self, nodes: &[Node]) -> Vec<bool> {
        self.bindings
            .iter()
            .map(|binding| {
                nodes.iter().any(|node| {
                    node.name == binding.name
                        && import_resolver::may_be_named_default(node.kind)
                        && import_resolver::is_module_binding(node, binding.declarations.as_deref())
                })
            })
            .collect()
    }
}

/// A surface as its row stores it: with every project file its sources
/// resolved to when the row was written, so a barrel that forwarded a file
/// still names it once the file is gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceRow {
    pub digest: String,
    pub sources: Vec<String>,
    /// [`resolve_targets`] of `sources`: sorted, each file once.
    pub targets: Vec<String>,
}

impl SurfaceRow {
    /// `surface` with its sources resolved in the project `context` sees.
    pub fn resolved(
        file_path: &str,
        surface: &ModuleSurface,
        context: &dyn ResolutionContext,
    ) -> Self {
        Self {
            digest: surface.digest.clone(),
            sources: surface.sources.clone(),
            targets: resolve_targets(file_path, &surface.sources, context),
        }
    }

    /// The row's `project_metadata` value.
    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("a surface row is plain JSON")
    }

    /// A row read back; `None` for a value this build does not understand.
    pub fn decode(value: &str) -> Option<Self> {
        serde_json::from_str::<Self>(value).ok()
    }
}

/// Whether a file of this path and language can have a surface: a JS-family
/// path, or a file in a language whose modules another file imports.
pub fn has_module_surface(file_path: &str, language: Language) -> bool {
    crate::context::is_js_family_path_pub(file_path)
        || matches!(
            language,
            Language::TypeScript
                | Language::JavaScript
                | Language::Tsx
                | Language::Jsx
                | Language::ArkTs
                | Language::Vue
                | Language::Svelte
                | Language::Astro
        )
}

/// The surface of `file_path` read from `text`, or `None` when it is the
/// default one. `text` is `None` when the file was not read (over the size
/// limit, or no source), which the resolver reads as no facts at all.
pub fn module_surface(
    file_path: &str,
    language: Language,
    text: Option<&str>,
) -> Option<ModuleSurface> {
    if !has_module_surface(file_path, language) {
        return None;
    }
    let Some(text) = text else {
        return Some(ModuleSurface {
            digest: hash_content("surface/1\nunread\n"),
            sources: Vec::new(),
            defaults: Vec::new(),
            bindings: Vec::new(),
        });
    };
    let (canonical, sources, defaults, bindings) = canonical_surface(file_path, text);
    (canonical != DEFAULT_CANONICAL).then(|| ModuleSurface {
        digest: hash_content(&canonical),
        sources,
        defaults,
        bindings,
    })
}

/// The languages a barrel's sources can be resolved in: `find_exported_symbol`
/// follows a re-export with the language of the import it resolves, and each
/// orders extensions its own way (`./inner` is `inner.ts` from TypeScript,
/// `inner.js` from JavaScript).
const RESOLUTION_LANGUAGES: [Language; 8] = [
    Language::TypeScript,
    Language::Tsx,
    Language::JavaScript,
    Language::Jsx,
    Language::Vue,
    Language::Svelte,
    Language::Astro,
    Language::ArkTs,
];

/// Every project file one of `sources`, forwarded by `file_path`, resolves to
/// in the project `context` sees, in any language an import following it can
/// be written in: sorted, each file once.
pub fn resolve_targets(
    file_path: &str,
    sources: &[String],
    context: &dyn ResolutionContext,
) -> Vec<String> {
    let mut targets = std::collections::BTreeSet::new();
    for source in sources {
        for language in RESOLUTION_LANGUAGES {
            targets.extend(import_resolver::resolve_import_path(
                source, file_path, language, context,
            ));
        }
    }
    targets.into_iter().collect()
}

/// A [`canonical_surface`]: the encoding, the forwarded specifiers, the
/// default names and what the declarations of each bound one are.
type Canonical = (String, Vec<String>, Vec<DefaultName>, Vec<BindingReading>);

/// The canonical encoding of every fact, the forwarded specifiers and the
/// names the default export is bound to. Each fact is computed by the
/// function resolution itself calls, so whatever it reads differently moves
/// the encoding.
fn canonical_surface(file_path: &str, text: &str) -> Canonical {
    fn forward(source: &str, sources: &mut Vec<String>) {
        if !sources.iter().any(|known| known == source) {
            sources.push(source.to_string());
        }
    }
    fn bind(name: &str, declared: bool, defaults: &mut Vec<DefaultName>) {
        if !defaults
            .iter()
            .any(|known| known.name == name && known.declared == declared)
        {
            defaults.push(DefaultName {
                name: name.to_string(),
                declared,
            });
        }
    }
    let mut out = String::from(DEFAULT_CANONICAL);
    let mut sources: Vec<String> = Vec::new();
    let mut defaults: Vec<DefaultName> = Vec::new();
    // The names bound by `export default X` or `export { X as default }`,
    // read at the top level, and by `module.exports = X`, read where it is.
    let mut bound: Vec<(String, Option<usize>)> = Vec::new();
    let mut bound_at = |name: &str, at: Option<usize>| {
        if !bound.iter().any(|known| known.0 == name && known.1 == at) {
            bound.push((name.to_string(), at));
        }
    };
    // `get_re_exports` reads a JS-family barrel with the TypeScript rules,
    // and any other file with the importer's: TypeScript is the superset.
    let re_exports = import_resolver::extract_re_exports(text, Language::TypeScript);
    for re_export in &re_exports {
        let _ = match &re_export {
            ReExport::Wildcard { source } => {
                forward(source, &mut sources);
                writeln!(out, "wildcard\t{source}")
            }
            ReExport::Namespace {
                exported_name,
                source,
            } => {
                forward(source, &mut sources);
                writeln!(out, "namespace\t{exported_name}\t{source}")
            }
            ReExport::Named {
                exported_name,
                original_name,
                source,
            } => {
                forward(source, &mut sources);
                writeln!(out, "named\t{exported_name}\t{original_name}\t{source}")
            }
            ReExport::LocalAlias {
                exported_name,
                original_name,
            } => {
                if exported_name == "default" {
                    bind(original_name, false, &mut defaults);
                    bound_at(original_name, None);
                }
                writeln!(out, "local\t{exported_name}\t{original_name}")
            }
            ReExport::CommonJsAlias {
                exported_name,
                original_name,
            } => writeln!(out, "commonjs\t{exported_name}\t{original_name}"),
        };
    }
    // A namespace import an export clause hands on, zod's `import * as z from
    // './external'; export { z }`, is that module to an importer of `z`
    // (`namespace_export_module`, upstream #2951).
    let clause_locals: std::collections::BTreeSet<&str> = re_exports
        .iter()
        .filter_map(|re_export| match re_export {
            ReExport::LocalAlias { original_name, .. } => Some(original_name.as_str()),
            _ => None,
        })
        .collect();
    if !clause_locals.is_empty() {
        for mapping in import_resolver::extract_import_mappings(text, Language::TypeScript) {
            if mapping.is_namespace && clause_locals.contains(mapping.local_name.as_str()) {
                forward(&mapping.source, &mut sources);
                let _ = writeln!(
                    out,
                    "namespace-import\t{}\t{}",
                    mapping.local_name, mapping.source
                );
            }
        }
    }
    let facts = SourceFacts::new(Arc::from(text));
    if import_resolver::is_js_family_file(file_path) {
        let _ = match import_resolver::commonjs_default_of(text) {
            Some((CommonJsDefault::Forward(source), _)) => {
                forward(&source, &mut sources);
                writeln!(out, "commonjs-forward\t{source}")
            }
            Some((CommonJsDefault::Binding(name), at)) => {
                bind(&name, false, &mut defaults);
                bound_at(&name, Some(at));
                writeln!(out, "commonjs-default\t{name}")
            }
            None => Ok(()),
        };
        if import_resolver::has_esm_default_statement(text) {
            out.push_str("export-default\n");
        }
        // What each `export default` statement declares or names, which a
        // default import an export clause hands on binds (G24), read as
        // resolution reads it: off the comment-free text, so a statement
        // after a block comment on its line counts.
        if text.contains("default") {
            for statement in import_resolver::default_statements(facts.ts_comment_free().0) {
                let form = if statement.declared {
                    "declares"
                } else {
                    "names"
                };
                bind(&statement.name, statement.declared, &mut defaults);
                if !statement.declared {
                    bound_at(&statement.name, None);
                }
                let _ = writeln!(out, "default-statement\t{form}\t{}", statement.name);
            }
        }
        // What a tag imported from the module renders through (W7-09e).
        let (forwards, forwarded) = crate::frameworks::react::export_forwards(text);
        for line in forwards {
            out.push_str(&line);
            out.push('\n');
        }
        for source in forwarded {
            forward(&source, &mut sources);
        }
    }
    match crate::name_matcher::read_module_exports(&facts) {
        None => out.push_str("no-module\n"),
        Some(names) => {
            let mut names: Vec<String> = names.into_iter().collect();
            names.sort_unstable();
            for name in names {
                let _ = writeln!(out, "exports\t{name}");
            }
        }
    }
    if crate::name_matcher::is_sealed_by_text(&facts) {
        out.push_str("sealed\n");
    }
    // Whether each declaration of a bound name binds it for the module,
    // which extraction's nodes don't tell (a function, a block or a function
    // expression around a declaration decides; a block makes no node): a
    // declaration that comes or goes, or comes to bind or stops, moves the
    // digest; where it is does not.
    let bindings: Vec<BindingReading> = bound
        .into_iter()
        .map(|(name, at)| {
            let declarations =
                crate::js_call_scope::module_declarations(file_path, &facts, &name, at);
            let read: String = match &declarations {
                None => "unread".to_string(),
                Some(declarations) => declarations
                    .iter()
                    .map(|declaration| if declaration.binds { 'b' } else { '-' })
                    .collect(),
            };
            let scope = if at.is_some() { "commonjs" } else { "module" };
            let _ = writeln!(out, "binding\t{scope}\t{name}\t{read}");
            BindingReading { name, declarations }
        })
        .collect();
    let svelte = file_path.ends_with(".svelte");
    if svelte || file_path.ends_with(".vue") {
        for block in crate::sfc_scripts::read_script_blocks(&facts, svelte) {
            let _ = writeln!(
                out,
                "script\t{}\t{}\t{}",
                block.start, block.end, block.exported
            );
        }
    }
    (out, sources, defaults, bindings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(path: &str, text: &str) -> Option<String> {
        module_surface(path, Language::TypeScript, Some(text)).map(|surface| surface.digest)
    }

    #[test]
    fn a_module_exporting_at_its_declarations_has_the_default_surface() {
        assert_eq!(
            digest("src/a.ts", "export function f() {\n  return 1;\n}\n"),
            None
        );
        assert_eq!(
            digest(
                "src/a.ts",
                "import { x } from './x';\nexport const y = x + 1;\n// export * from './z';\n"
            ),
            None
        );
        assert_eq!(
            module_surface("src/main.py", Language::Python, Some("export * from './x'")),
            None
        );
    }

    #[test]
    fn comments_and_bodies_leave_the_digest_alone() {
        let before = "export * from './a';\nexport function f() {\n  return 1;\n}\n";
        let after = "// the barrel\nexport * from './a';\nexport function f() {\n  return 2;\n}\n";
        assert!(digest("src/i.ts", before).is_some());
        assert_eq!(digest("src/i.ts", before), digest("src/i.ts", after));
    }

    #[test]
    fn every_kind_of_fact_moves_the_digest() {
        let base = "import { q } from './q';\nexport { q };\nexport function f() {}\n";
        let variants = [
            "import { q } from './q';\nexport { q };\nexport function f() {}\nexport * from './a';\n",
            "import { q } from './q';\nexport { q };\nexport function f() {}\nexport * as ns from './a';\n",
            "import { q } from './q';\nexport { q };\nexport function f() {}\nexport { a as b } from './a';\n",
            "import { q } from './q';\nexport { q as r };\nexport function f() {}\n",
            "import { q } from './q';\nexport { q };\nexport function f() {}\nexport default q;\n",
            "import { q } from './q';\nexport function f() {}\n",
            "import { q } from './q';\nfunction f() {}\n",
            "function f() {}\n",
        ];
        let base_digest = digest("src/m.ts", base);
        assert!(base_digest.is_some());
        let mut seen = vec![base_digest.clone()];
        for variant in variants {
            let moved = digest("src/m.ts", variant);
            assert!(
                !seen.contains(&moved),
                "{variant:?} kept a digest: {moved:?}"
            );
            seen.push(moved);
        }
        let cjs = |text: &str| module_surface("src/c.js", Language::JavaScript, Some(text));
        let forward_a = cjs("module.exports = require('./a');\n").expect("a forward");
        assert_eq!(forward_a.sources, ["./a"]);
        let forward_b = cjs("module.exports = require('./b');\n").expect("a forward");
        assert_ne!(forward_a.digest, forward_b.digest);
        assert_ne!(
            cjs("module.exports = parse;\n").map(|s| s.digest),
            cjs("module.exports = format;\n").map(|s| s.digest)
        );
    }

    /// W7-09e: an import one of the module's own exports names or holds is
    /// forwarded. Re-pointing it, holding another binding or wrapping it
    /// moves the digest, and its specifier is among the sources; an import
    /// the module only uses, and an export that ends at a declaration of the
    /// file, add nothing.
    #[test]
    fn an_import_an_export_forwards_moves_the_digest() {
        let surface = |text: &str| module_surface("src/index.ts", Language::TypeScript, Some(text));
        let app = surface("import Sidebar from './App';\n\nexport default Sidebar;\n")
            .expect("a forward");
        let shared = surface("import Sidebar from './Shared';\n\nexport default Sidebar;\n")
            .expect("a forward");
        assert_eq!(app.sources, ["./App"]);
        assert_eq!(shared.sources, ["./Shared"]);
        assert_ne!(app.digest, shared.digest);
        let held = surface(
            "import Shared from './Shared';\n\nconst Sidebar = Shared;\n\nexport default Sidebar;\n",
        )
        .expect("a held forward");
        assert_eq!(held.sources, ["./Shared"]);
        assert_ne!(held.digest, shared.digest);
        let later = |module: &str| {
            surface(&format!(
                "import App from '{module}';\n\nconst unused = 1, Sidebar = App;\n\nexport default Sidebar;\n"
            ))
            .expect("a later declarator's forward")
        };
        assert_eq!(later("./App").sources, ["./App"]);
        assert_ne!(later("./App").digest, later("./Shared").digest);
        let listed = surface(
            "import AvatarWithHoverCard from './AvatarWithHoverCard';\n\nconst Avatar = AvatarWithHoverCard;\n\nexport { Avatar };\n",
        )
        .expect("a listed forward");
        assert_eq!(listed.sources, ["./AvatarWithHoverCard"]);
        assert_ne!(
            surface("import Page from './Page';\nexport default withAuth(Page);\n")
                .map(|s| s.digest),
            surface("import Page from './Page';\nexport default Page;\n").map(|s| s.digest)
        );
        assert_eq!(
            surface("import { x } from './x';\nexport function f() {\n  return x;\n}\n"),
            None
        );
        assert_eq!(
            surface(
                "import { observer } from 'mobx-react';\nfunction AppSidebar() {}\nexport default observer(AppSidebar);\n"
            )
            .map(|s| s.sources),
            Some(Vec::new())
        );
    }

    #[test]
    fn sources_are_the_forwarded_specifiers_in_order() {
        let surface = module_surface(
            "src/index.ts",
            Language::TypeScript,
            Some("export * from './b';\nexport { x } from './a';\nexport * as ns from './b';\n"),
        )
        .expect("a barrel");
        assert_eq!(surface.sources, ["./b", "./a"]);
    }

    #[test]
    fn a_component_script_block_moving_moves_the_digest() {
        let surface = |text: &str| {
            module_surface("src/App.svelte", Language::Svelte, Some(text)).map(|s| s.digest)
        };
        let instance = "<script>\n  export let a = 1;\n</script>\n";
        let module = "<script context=\"module\">\n  export let a = 1;\n</script>\n";
        assert_ne!(surface(instance), surface(module));
    }

    #[test]
    fn an_unread_file_has_a_surface_of_its_own() {
        let unread = module_surface("src/big.ts", Language::TypeScript, None).expect("unread");
        assert!(unread.sources.is_empty());
        assert_ne!(
            Some(unread.digest),
            digest("src/big.ts", "export * from './a';\n")
        );
    }

    fn node(kind: codegraph_core::types::NodeKind, name: &str) -> Node {
        Node {
            id: format!("{}:{name}", kind.as_str()),
            kind,
            name: name.to_string(),
            qualified_name: name.to_string(),
            file_path: "src/m.ts".to_string(),
            language: Language::TypeScript,
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 1,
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
        }
    }

    #[test]
    fn the_defaults_are_the_names_the_text_binds_the_default_to() {
        let names = |path: &str, text: &str| -> Vec<(String, bool)> {
            module_surface(path, Language::TypeScript, Some(text))
                .map(|surface| surface.defaults)
                .unwrap_or_default()
                .into_iter()
                .map(|default| (default.name, default.declared))
                .collect()
        };
        assert_eq!(
            names("src/m.ts", "export default function f() {}\n"),
            [("f".to_string(), true)]
        );
        // The statement and the alias read the same binding once.
        assert_eq!(
            names("src/m.ts", "const g = 1;\nexport default g;\n"),
            [("g".to_string(), false)]
        );
        assert_eq!(
            names("src/m.ts", "function h() {}\nexport { h as default, h };\n"),
            [("h".to_string(), false)]
        );
        assert_eq!(
            names("src/m.js", "const k = 1;\nmodule.exports = k;\n"),
            [("k".to_string(), false)]
        );
        assert!(
            names(
                "src/m.ts",
                "export default wrap(x);\nexport * from './y';\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn a_statement_after_a_block_comment_moves_the_digest() {
        let expression = "function f() {}\n/* the hook */ export default wrap(f);\n";
        let declaration = "/* the hook */ export default function f() {}\n";
        assert_ne!(
            digest("src/m.ts", expression),
            digest("src/m.ts", declaration)
        );
        assert_eq!(
            module_surface("src/m.ts", Language::TypeScript, Some(declaration))
                .map(|surface| surface.defaults.len()),
            Some(1)
        );
    }

    #[test]
    fn a_default_answers_by_the_kind_of_what_it_names() {
        use codegraph_core::types::NodeKind;
        let surface = module_surface(
            "src/m.ts",
            Language::TypeScript,
            Some("export default function f() {}\nexport { g as default };\n"),
        )
        .expect("a surface");
        // The clause's local is read with the re-exports, before the
        // statements.
        assert_eq!(
            surface
                .defaults
                .iter()
                .map(|default| (default.name.as_str(), default.declared))
                .collect::<Vec<_>>(),
            [("g", false), ("f", true)]
        );
        assert_eq!(
            surface.default_answers(&[node(NodeKind::Interface, "g")]),
            [false, false]
        );
        assert_eq!(
            surface.default_answers(&[node(NodeKind::Function, "f"), node(NodeKind::Class, "g")]),
            [true, true]
        );
        // A declared default is a function, class or component; a named one
        // may also be a constant or a variable.
        assert_eq!(
            surface
                .default_answers(&[node(NodeKind::Constant, "f"), node(NodeKind::Variable, "g")]),
            [true, false]
        );
        assert_eq!(
            surface.default_answers(&[node(NodeKind::Enum, "g"), node(NodeKind::TypeAlias, "f")]),
            [false, false]
        );
    }

    /// A module whose default names `useToken` declares it inside a
    /// namespace or module block, or outside one: its nodes can be the same
    /// either way (extraction makes no node for the block, and the
    /// declaration keeps its line and column), so the digest is what tells
    /// a block that comes or goes around it, whatever the block's name.
    /// Where the block's braces are does not move it, nor do the words in
    /// a comment or a string.
    #[test]
    fn a_block_around_a_default_moves_the_digest() {
        let outside =
            "// api\nexport function useToken() { return 0; }\n//\nexport default useToken;\n";
        let variants = [
            "namespace api {\nexport function useToken() { return 0; }\n}\nexport default useToken;\n",
            "module api {\nexport function useToken() { return 0; }\n}\nexport default useToken;\n",
            "namespace a.b {\nexport function useToken() { return 0; }\n}\nexport default useToken;\n",
            "namespace 工具 {\nexport function useToken() { return 0; }\n}\nexport default useToken;\n",
            "declare module 'x' {\nexport function useToken() { return 0; }\n}\nexport default useToken;\n",
            "declare global {\nexport function useToken() { return 0; }\n}\nexport default useToken;\n",
        ];
        let base = digest("src/m.ts", outside);
        assert!(base.is_some());
        for variant in variants {
            assert_ne!(digest("src/m.ts", variant), base, "{variant}");
        }
        assert_eq!(
            digest("src/m.ts", variants[0]),
            digest(
                "src/m.ts",
                "namespace api\n{\nexport function useToken() { return 0; }\n}\nexport default useToken;\n"
            )
        );
        assert_eq!(
            digest(
                "src/m.ts",
                "// namespace api {\nexport function useToken() { return 0; }\nconst s = 'module x {';\nexport default useToken;\n"
            ),
            digest(
                "src/m.ts",
                "// \nexport function useToken() { return 0; }\nconst s = '';\nexport default useToken;\n"
            )
        );
    }

    /// A bodiless declaration of the default's name, which extraction makes
    /// no node for, that gains a body beside a nested function of the name
    /// moves the digest: only declarations with a body are read, so the
    /// module comes to declare one that binds; so do a destructured binding
    /// and a block's function of the name that trade places. A sync also reads the answers
    /// of a file's nodes before and after its change against the surface
    /// after it: a destructured hook whose node extraction makes only once
    /// the module imports RTK Query flips the answer though the text's
    /// declarations read the same, as does a default that moves out of a
    /// namespace. A declared default is read by no binding. The nodes are
    /// what extraction makes of each text.
    #[test]
    fn a_default_gaining_a_module_binding_flips_its_answer() {
        let nodes = |text: &str| {
            codegraph_extract::extract_source("src/m.ts", text, Some(Language::TypeScript)).nodes
        };
        let declared_only = "declare function useToken(): number;\n(function () {\n  function useToken() { return 0; }\n})();\nexport default useToken;\n";
        let defined = "function useToken(): number { return 1; }\n(function () {\n  function useToken() { return 0; }\n})();\nexport default useToken;\n";
        assert_ne!(
            digest("src/m.ts", declared_only),
            digest("src/m.ts", defined)
        );
        // A destructured binding (no node) and a block's function of the name
        // that trade places move it too: the reading tells the one from the
        // other.
        assert_ne!(
            digest(
                "src/m.ts",
                "const { useToken } = api;\n{\nfunction useToken() { return 0; }\n}\nexport default useToken;\n"
            ),
            digest(
                "src/m.ts",
                "// x\n\nfunction useToken() { return 0; }\n{ const { useToken } = api; }\nexport default useToken;\n"
            )
        );
        let destructured = "const api = makeHooks();\nexport const { useToken } = api;\n(function () {\n  function useToken() { return 0; }\n})();\nexport default useToken;\n";
        let constant = "const api = makeHooks();\nexport const useToken = api.useToken;\n(function () {\n  function useToken() { return 0; }\n})();\nexport default useToken;\n";
        assert_eq!(
            digest("src/m.ts", destructured),
            digest("src/m.ts", constant)
        );
        let inside = "namespace api { export function useToken() { return 0; } }\nexport default useToken;\n";
        let outside = "namespace api { export const x = 1; }\nfunction useToken() {\n  return 0;\n}\nexport default useToken;\n";
        for (before, after) in [(destructured, constant), (inside, outside)] {
            let surface =
                module_surface("src/m.ts", Language::TypeScript, Some(after)).expect("a surface");
            let (old, new) = (nodes(before), nodes(after));
            assert_eq!(surface.default_answers(&old), surface.default_answers(&new));
            assert_eq!(surface.module_binding_answers(&old), [false], "{after}");
            assert_eq!(surface.module_binding_answers(&new), [true], "{after}");
        }
        let declared = "namespace api {}\nexport default function useToken() {}\n";
        let surface =
            module_surface("src/m.ts", Language::TypeScript, Some(declared)).expect("a surface");
        assert_eq!(
            surface.module_binding_answers(&nodes(declared)),
            Vec::<bool>::new()
        );
    }

    /// A function, a block or a function expression around a default's
    /// declaration decides whether it binds the name for the module, which
    /// its node does not tell (an `if` block keeps the node's line and
    /// column): each moves the digest, and the same declaration read the
    /// same way holds it.
    #[test]
    fn a_function_or_a_block_around_a_default_moves_the_digest() {
        let top = "// ready\nfunction useToken() { return 0; }\n//\nexport default useToken;\n";
        let base = digest("src/m.ts", top);
        for variant in [
            "if (ready) {\nfunction useToken() { return 0; }\n}\nexport default useToken;\n",
            "(function () {\nfunction useToken() { return 0; }\n})();\nexport default useToken;\n",
            "export const x =\nfunction useToken() { return 0; };\nexport default useToken;\n",
        ] {
            assert_ne!(digest("src/m.ts", variant), base, "{variant}");
        }
        assert_eq!(
            digest(
                "src/m.ts",
                "// set\nfunction useToken() { return 1; }\n// go\nexport default useToken;\n"
            ),
            base
        );
    }

    #[test]
    fn a_row_round_trips_and_rejects_another_format() {
        let row = SurfaceRow {
            digest: "d".into(),
            sources: vec!["./a".into(), "pkg".into()],
            targets: vec!["src/a.js".into(), "src/a.ts".into()],
        };
        assert_eq!(SurfaceRow::decode(&row.encode()), Some(row));
        // Format 1 aligned a nullable target with each source.
        assert_eq!(
            SurfaceRow::decode(r#"{"digest":"d","sources":["./a"],"targets":[null]}"#),
            None
        );
        assert_eq!(SurfaceRow::decode("not json"), None);
    }
}
