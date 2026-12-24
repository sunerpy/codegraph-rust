//! Vue / Nuxt [`FrameworkResolver`]s — ports
//! `upstream resolution/frameworks/vue.ts`: [`VueResolver`] reads Vue
//! component references, compiler macros and Nuxt auto-imports;
//! [`NuxtResolver`] reads Nuxt's file-based routes.

use std::sync::OnceLock;

use codegraph_core::types::{EdgeKind, Language, NodeKind};
use regex::Regex;

use super::component_folder::in_referencing_folder;
use super::page_component::{page_component_ref, resolve_page_component};
use super::{framework_node, sole};
use crate::framework::FrameworkResolver;
use crate::import_resolver::{is_js_path_import_ref, resolve_import_path};
use crate::types::{
    FrameworkResolverExtractionResult, RefView, ResolutionContext, ResolvedBy, ResolvedRef,
};

/// Vue 3 compiler macros (`VUE_COMPILER_MACROS`, vue.ts:14-22).
const VUE_COMPILER_MACROS: [&str; 7] = [
    "defineProps",
    "defineEmits",
    "defineExpose",
    "defineOptions",
    "defineSlots",
    "defineModel",
    "withDefaults",
];

/// Nuxt auto-imported composables (`NUXT_AUTO_IMPORTS`, vue.ts:27-67).
const NUXT_AUTO_IMPORTS: [&str; 30] = [
    "useRoute",
    "useRouter",
    "navigateTo",
    "abortNavigation",
    "useFetch",
    "useAsyncData",
    "useLazyFetch",
    "useLazyAsyncData",
    "refreshNuxtData",
    "useState",
    "clearNuxtState",
    "useHead",
    "useSeoMeta",
    "useServerSeoMeta",
    "useRuntimeConfig",
    "useAppConfig",
    "useNuxtApp",
    "useCookie",
    "useError",
    "createError",
    "showError",
    "clearError",
    "definePageMeta",
    "defineNuxtConfig",
    "defineNuxtPlugin",
    "defineNuxtRouteMiddleware",
    "useRequestHeaders",
    "useRequestEvent",
    "useRequestFetch",
    "useRequestURL",
];

/// Nuxt virtual module prefixes (`NUXT_VIRTUAL_MODULES`, vue.ts:72-78).
const NUXT_VIRTUAL_MODULES: [&str; 5] = ["#imports", "#components", "#app", "#build", "#head"];

/// Vue / Nuxt resolver (`vueResolver`, vue.ts:80-265).
pub struct VueResolver;

impl FrameworkResolver for VueResolver {
    fn name(&self) -> &str {
        "vue"
    }

    // Ports vueResolver.detect (vue.ts:83-101).
    fn detect(&self, context: &dyn ResolutionContext) -> bool {
        if let Some(package_json) = context.read_file("package.json") {
            if let Ok(pkg) = serde_json::from_str::<serde_json::Value>(&package_json) {
                if dep_present(&pkg, &["vue", "nuxt", "@nuxt/kit"]) {
                    return true;
                }
            }
        }
        context
            .get_all_files_shared()
            .iter()
            .any(|f| f.ends_with(".vue"))
    }

    // Ports vueResolver.resolve (vue.ts:103-188).
    /// A Vue app's macros, auto-imports and components are its scripts'
    /// (upstream #2210): mealie's Python `QueryFilterBuilder(...)` is not the
    /// `QueryFilterBuilder.vue` component.
    fn resolve_languages(&self) -> Option<&[Language]> {
        const LANGS: [Language; 5] = [
            Language::Vue,
            Language::JavaScript,
            Language::TypeScript,
            Language::Tsx,
            Language::Jsx,
        ];
        Some(&LANGS)
    }

    fn resolve(&self, reference: &RefView, context: &dyn ResolutionContext) -> Option<ResolvedRef> {
        let name = &reference.reference_name;

        // Pattern 1: compiler macros (vue.ts:104-112).
        if VUE_COMPILER_MACROS.contains(&name.as_str()) {
            return Some(self_resolved(reference, 1.0));
        }

        // Pattern 2: Nuxt auto-imported composables (vue.ts:114-122), unless
        // the file declares its own function of that name, which shadows the
        // auto-import: elk's lists page calls its own `clearError(true)`, not
        // Nuxt's (upstream #2357).
        if NUXT_AUTO_IMPORTS.contains(&name.as_str()) && !declares_own_function(reference, context)
        {
            return Some(self_resolved(reference, 1.0));
        }

        // A module an import names by path is the file the path names: the
        // import resolver's to find, through tsconfig paths, workspace
        // packages and the `@/` and `~/` conventions, and to link (upstream
        // #2633). Answering here took that from it: this linked the first
        // node of the file, and `#app/…` the importing file itself, so no
        // importer's edge reached the module's file node for sync to follow.
        if is_js_path_import_ref(reference) {
            let path = &reference.reference_name;
            let from = &reference.file_path;
            if module_file_node(
                resolve_import_path(path, from, reference.language, context),
                reference,
                context,
            )
            .is_some()
            {
                return None;
            }
            // What only a Vue app's bundler finds from a plain script: a
            // component named without `.vue`, or a folder's `index.vue`
            // (`import Layout from '@/layout'`). An SFC's own imports already
            // look for those. Linked to the file, as the import resolver
            // links one.
            if reference.language != Language::Vue
                && VUE_ALIAS_PREFIXES
                    .iter()
                    .any(|prefix| path.starts_with(prefix))
                && let Some(file_node) = module_file_node(
                    resolve_import_path(path, from, Language::Vue, context),
                    reference,
                    context,
                )
            {
                return Some(framework_resolved(reference, file_node, 0.9));
            }
        }

        // Pattern 3: Nuxt virtual module imports (vue.ts:124-134), which no
        // file of the project is.
        if reference.reference_kind == EdgeKind::Imports && name.starts_with('#') {
            if NUXT_VIRTUAL_MODULES.iter().any(|p| name.starts_with(p)) {
                return Some(self_resolved(reference, 1.0));
            }
        }

        // Pattern 6: PascalCase component refs from `calls` (vue.ts:174-185).
        if is_pascal_case(name) && reference.reference_kind == EdgeKind::Calls {
            if let Some(target) = resolve_component(name, &reference.file_path, context) {
                return Some(framework_resolved(reference, target, 0.8));
            }
        }

        None
    }
}

/// Nuxt's file-based routes: `pages/` screens, `server/api/` endpoints and
/// `middleware/` (`nuxtResolver`, upstream #2130). Its own resolver,
/// detected only in a Nuxt app: a plain Vue app keeps its views in a
/// `pages/` folder just as often (halo's console does), and those are
/// components a router config names, not addresses.
pub struct NuxtResolver;

impl FrameworkResolver for NuxtResolver {
    fn name(&self) -> &str {
        "nuxt"
    }

    fn app_dependencies(&self) -> Option<&'static [&'static str]> {
        Some(&NUXT_APP_DEPENDENCIES)
    }

    fn detect(&self, context: &dyn ResolutionContext) -> bool {
        super::package_deps::depends_on(context, &NUXT_APP_DEPENDENCIES)
            || context
                .get_all_files_shared()
                .iter()
                .any(|file| nuxt_config_regex().is_match(file))
    }

    /// A page route names the component its file is (upstream #2267).
    fn resolve(&self, reference: &RefView, context: &dyn ResolutionContext) -> Option<ResolvedRef> {
        resolve_page_component(reference, context)
    }

    fn extract(
        &self,
        file_path: &str,
        _content: &str,
        _context: &crate::framework::FrameworkExtractionContext,
    ) -> Option<FrameworkResolverExtractionResult> {
        let mut nodes = Vec::new();
        let mut references = Vec::new();
        // Forward slashes, and a leading `/` so an app at the repository
        // root (`pages/index.vue`) is found by the same `/pages/` search as
        // a nested one.
        let normalized = format!("/{}", file_path.replace('\\', "/"));

        // Nuxt page routes (pages/ directory).
        if let Some(pages_index) = normalized.find("/pages/")
            && normalized.ends_with(".vue")
            && let Some(route_path) =
                file_path_to_nuxt_route(&normalized, pages_index + "/pages/".len())
        {
            let route = framework_node(
                format!("route:{file_path}:{route_path}:1"),
                NodeKind::Route,
                route_path.clone(),
                format!("{file_path}::route:{route_path}"),
                file_path.to_string(),
                1,
                1,
                0,
                0,
                Language::Vue,
                false,
            );
            references.push(page_component_ref(&route, ".vue", Language::Vue));
            nodes.push(route);
        }

        // Nuxt API routes (server/api/ directory).
        if let Some(api_index) = normalized.find("/server/api/") {
            let after_api = &normalized[api_index + "/server/api/".len()..];
            let route_name = nuxt_params(&strip_trailing_index(&strip_extension(after_api)));
            let api_route = if route_name.is_empty() {
                "/api".to_string()
            } else {
                format!("/api/{route_name}")
            };
            let lang = if normalized.ends_with(".vue") {
                Language::Vue
            } else {
                Language::TypeScript
            };
            nodes.push(framework_node(
                format!("route:{file_path}:{api_route}:1"),
                NodeKind::Route,
                api_route.clone(),
                format!("{file_path}::route:{api_route}"),
                file_path.to_string(),
                1,
                1,
                0,
                0,
                lang,
                false,
            ));
        }

        // Nuxt middleware (middleware/ directory).
        if let Some(mw_index) = normalized.find("/middleware/") {
            let after_mw = &normalized[mw_index + "/middleware/".len()..];
            let mw_name = strip_extension(after_mw);
            let lang = if normalized.ends_with(".vue") {
                Language::Vue
            } else {
                Language::TypeScript
            };
            nodes.push(framework_node(
                format!("middleware:{file_path}:{mw_name}:1"),
                NodeKind::Function,
                mw_name.to_string(),
                format!("{file_path}::middleware:{mw_name}"),
                file_path.to_string(),
                1,
                1,
                0,
                0,
                lang,
                false,
            ));
        }

        Some(FrameworkResolverExtractionResult { nodes, references })
    }
}

/// The packages a Nuxt app declares (`appDependencies`).
const NUXT_APP_DEPENDENCIES: [&str; 3] = ["nuxt", "nuxt3", "@nuxt/kit"];

/// `{ ...dependencies, ...devDependencies }` membership test (vue.ts:89-90).
fn dep_present(pkg: &serde_json::Value, keys: &[&str]) -> bool {
    let in_section = |section: &str| -> bool {
        pkg.get(section)
            .and_then(|d| d.as_object())
            .is_some_and(|deps| keys.iter().any(|k| deps.contains_key(*k)))
    };
    in_section("dependencies") || in_section("devDependencies")
}

/// A ref that resolves to its own source node (compiler macros / auto-imports).
/// Does the reference's own file declare a function (or a const holding one)
/// of the referenced name (upstream #2357 `declaresOwnFunction`)?
fn declares_own_function(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    context
        .get_nodes_in_file_shared(&reference.file_path)
        .iter()
        .any(|node| {
            node.name == reference.reference_name
                && matches!(
                    node.kind,
                    NodeKind::Function | NodeKind::Constant | NodeKind::Variable
                )
        })
}

fn self_resolved(reference: &RefView, confidence: f64) -> ResolvedRef {
    ResolvedRef::new(
        reference.clone(),
        reference.from_node_id.clone(),
        confidence,
        ResolvedBy::Framework,
    )
}

fn framework_resolved(reference: &RefView, target_node_id: String, confidence: f64) -> ResolvedRef {
    ResolvedRef::new(
        reference.clone(),
        target_node_id,
        confidence,
        ResolvedBy::Framework,
    )
}

/// The alias prefixes a Vue app's imports name `src/` by, as Vue CLI and
/// Nuxt set them up (upstream `VUE_ALIAS_PREFIXES`, #2633).
const VUE_ALIAS_PREFIXES: [&str; 2] = ["@/", "~/"];

/// The id of the file node of `file`, a path an import resolved to: none for
/// a folder, an unindexed file or the importing file itself (upstream
/// `moduleFileNode`).
fn module_file_node(
    file: Option<String>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let file = file.filter(|file| *file != reference.file_path)?;
    context
        .get_nodes_in_file_shared(&file)
        .into_iter()
        .find(|node| node.kind == NodeKind::File)
        .map(|node| node.id.clone())
}

/// `isPascalCase` (vue.ts:270-272).
fn is_pascal_case(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Z][a-zA-Z0-9]*$").expect("pascal"))
        .is_match(s)
}

/// `resolveComponent` (vue.ts:277-308), the folder compared whole
/// ([`in_referencing_folder`]).
fn resolve_component(
    name: &str,
    from_file: &str,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let basename = format!("{name}.vue");
    let matches = context.get_files_by_basename_shared(&basename);
    if matches.is_empty() {
        return None;
    }

    let component_in = |file: &str| -> Option<String> {
        context
            .get_nodes_in_file_shared(file)
            .into_iter()
            .find(|n| n.kind == NodeKind::Component && n.name == name)
            .map(|n| n.id.clone())
    };

    // The files in the referencing file's folder or below it, else every
    // file of the basename, each tier resolved only through its sole file:
    // upstream takes the first of the folder's, several are ambiguous here.
    let near = in_referencing_folder(from_file, &matches, |f| f.as_str());
    if !near.is_empty() {
        return sole(near).and_then(|file| component_in(file));
    }

    // Only an unambiguous basename may resolve (vue.ts:307).
    sole(matches.iter()).and_then(|file| component_in(file))
}

/// `filePathToNuxtRoute`: a top-level `pages/index.vue` is `/` (upstream
/// #2130).
fn file_path_to_nuxt_route(normalized: &str, after_pages_start: usize) -> Option<String> {
    let after_pages = &normalized[after_pages_start..];
    // Remove .vue extension.
    let without_ext = after_pages.strip_suffix(".vue").unwrap_or(after_pages);
    // Remove an `index` segment at the end (index.vue -> parent route).
    let without_index = strip_trailing_index(without_ext);

    // [...slug] -> *slug, [[optional]] -> :optional?, [param] -> :param.
    let step1 = catch_all_regex()
        .replace_all(&without_index, "*$1")
        .into_owned();
    let step2 = optional_regex().replace_all(&step1, ":$1?").into_owned();
    let step3 = param_regex().replace_all(&step2, ":$1").into_owned();
    let route = format!("/{step3}");

    if route == "/" {
        return Some("/".to_string());
    }
    // Remove trailing slash.
    Some(route.strip_suffix('/').unwrap_or(&route).to_string())
}

/// `replace(/\.[^/.]+$/, '')` — remove the final extension only.
fn strip_extension(s: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\.[^/.]+$").expect("ext"))
        .replace(s, "")
        .into_owned()
}

/// `replace(/(?:^|\/)index$/, '')`: an `index` segment at the end.
fn strip_trailing_index(s: &str) -> String {
    if s == "index" {
        return String::new();
    }
    s.strip_suffix("/index").unwrap_or(s).to_string()
}

/// A server route's params, as a page's are: `[...slug]` -> `*slug`, `[id]`
/// -> `:id` (upstream #2130).
fn nuxt_params(s: &str) -> String {
    let catch_all = catch_all_regex().replace_all(s, "*$1");
    param_regex().replace_all(&catch_all, ":$1").into_owned()
}

fn nuxt_config_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:^|/)nuxt\.config\.(?:[cm]?[jt]s)$").expect("nuxt config"))
}

fn catch_all_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[\.\.\.([^\]]+)\]").expect("catch all"))
}

fn optional_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[\[([^\]]+)\]\]").expect("optional"))
}

fn param_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[([^\]]+)\]").expect("param"))
}

#[cfg(test)]
mod tests {
    /// Extraction context for a resolver that needs no project config.
    fn test_extraction_context() -> crate::framework::FrameworkExtractionContext {
        crate::framework::FrameworkExtractionContext::without_config("")
    }

    use super::*;
    use crate::types::ImportMapping;
    use codegraph_core::types::Node;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Ctx {
        files: HashMap<String, String>,
        nodes: Vec<Node>,
    }

    impl Ctx {
        fn file(mut self, path: &str, content: &str) -> Self {
            self.files.insert(path.to_string(), content.to_string());
            self
        }
        fn node(mut self, n: Node) -> Self {
            self.nodes.push(n);
            self
        }
    }

    impl ResolutionContext for Ctx {
        fn get_nodes_in_file(&self, file_path: &str) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.file_path == file_path)
                .cloned()
                .collect()
        }
        fn get_nodes_by_name(&self, name: &str) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.name == name)
                .cloned()
                .collect()
        }
        fn get_nodes_by_qualified_name(&self, q: &str) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.qualified_name == q)
                .cloned()
                .collect()
        }
        fn get_nodes_by_kind(&self, kind: NodeKind) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.kind == kind)
                .cloned()
                .collect()
        }
        fn file_exists(&self, file_path: &str) -> bool {
            self.files.contains_key(file_path)
        }
        fn read_file(&self, file_path: &str) -> Option<String> {
            self.files.get(file_path).cloned()
        }
        fn get_project_root(&self) -> &str {
            "/project"
        }
        fn get_all_files(&self) -> Vec<String> {
            self.files.keys().cloned().collect()
        }
        fn get_nodes_by_lower_name(&self, lower: &str) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.name.to_lowercase() == lower)
                .cloned()
                .collect()
        }
        fn get_node_by_id(&self, id: &str) -> Option<Node> {
            self.nodes.iter().find(|n| n.id == id).cloned()
        }
        fn get_import_mappings(&self, _f: &str, _l: Language) -> Vec<ImportMapping> {
            Vec::new()
        }
    }

    fn mk_node(id: &str, kind: NodeKind, name: &str, file: &str) -> Node {
        Node {
            id: id.to_string(),
            kind,
            name: name.to_string(),
            qualified_name: format!("{file}::{name}"),
            file_path: file.to_string(),
            language: Language::Vue,
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 0,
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

    fn a_ref(name: &str, kind: EdgeKind, file: &str) -> RefView {
        RefView {
            row_id: None,
            from_node_id: format!("from:{file}"),
            reference_name: name.to_string(),
            reference_kind: kind,
            line: 1,
            column: 0,
            file_path: file.to_string(),
            language: Language::Vue,
            is_function_ref: false,
            reference_subkind: None,
        }
    }

    // -- pure helpers -------------------------------------------------------

    #[test]
    fn is_pascal_case_units() {
        assert!(is_pascal_case("MyComp"));
        assert!(!is_pascal_case("myComp"));
        assert!(!is_pascal_case(""));
    }

    #[test]
    fn strip_extension_and_index_and_dir() {
        assert_eq!(strip_extension("foo/bar.ts"), "foo/bar");
        assert_eq!(strip_extension("no_ext"), "no_ext");
        assert_eq!(strip_trailing_index("users/index"), "users");
        assert_eq!(strip_trailing_index("users"), "users");
    }

    // -- detect -------------------------------------------------------------

    #[test]
    fn detect_via_nuxt_dep_and_dev_dep() {
        let ctx = Ctx::default().file("package.json", r#"{"devDependencies":{"nuxt":"3"}}"#);
        assert!(VueResolver.detect(&ctx));
        let ctx2 = Ctx::default().file("package.json", r#"{"dependencies":{"@nuxt/kit":"3"}}"#);
        assert!(VueResolver.detect(&ctx2));
    }

    #[test]
    fn detect_malformed_json_then_file_scan() {
        let ctx = Ctx::default()
            .file("package.json", "broken {")
            .file("src/A.vue", "<template/>");
        assert!(VueResolver.detect(&ctx));
    }

    #[test]
    fn detect_false_when_no_signal() {
        let ctx = Ctx::default().file("src/index.ts", "export const x=1;");
        assert!(!VueResolver.detect(&ctx));
    }

    // -- resolve: compiler macro / auto-import / virtual module -------------

    #[test]
    fn resolve_nuxt_auto_import_self() {
        let reference = a_ref("useFetch", EdgeKind::Calls, "src/App.vue");
        let r = VueResolver
            .resolve(&reference, &Ctx::default())
            .expect("resolves");
        assert_eq!(r.target_node_id, reference.from_node_id);
        assert_eq!(r.confidence, 1.0);
    }

    #[test]
    fn resolve_nuxt_virtual_module_import() {
        let reference = a_ref("#imports", EdgeKind::Imports, "src/App.vue");
        let r = VueResolver
            .resolve(&reference, &Ctx::default())
            .expect("resolves");
        assert_eq!(r.confidence, 1.0);
    }

    #[test]
    fn resolve_hash_import_unknown_virtual_module_none() {
        // Starts with '#' but is not a known virtual module prefix.
        let reference = a_ref("#unknown", EdgeKind::Imports, "src/App.vue");
        assert!(VueResolver.resolve(&reference, &Ctx::default()).is_none());
    }

    // -- resolve: @/ and ~/ alias imports -----------------------------------

    /// Rewritten for upstream #2633: a module an import names by path, found
    /// by the import resolver, is the import resolver's to link, so the Vue
    /// resolver no longer answers with a node of the file.
    #[test]
    fn resolve_at_alias_import_leaves_a_module_file_to_the_import_resolver() {
        let file = mk_node(
            "file:src/utils/x.ts",
            NodeKind::File,
            "x.ts",
            "src/utils/x.ts",
        );
        let target = mk_node(
            "var:src/utils/x.ts:x:1",
            NodeKind::Variable,
            "x",
            "src/utils/x.ts",
        );
        let ctx = Ctx::default()
            .file("src/utils/x.ts", "export const x=1;")
            .node(target)
            .node(file);
        let reference = a_ref("@/utils/x", EdgeKind::Imports, "src/App.vue");
        assert!(VueResolver.resolve(&reference, &ctx).is_none());
    }

    /// Rewritten for upstream #2633: what only a Vue bundler finds from a
    /// plain script, a folder's `index.vue` through `~/`, is the Vue
    /// resolver's, linked to the file.
    #[test]
    fn resolve_tilde_alias_import_of_a_folder_index_vue_from_a_script() {
        let file = mk_node(
            "file:src/lib/index.vue",
            NodeKind::File,
            "index.vue",
            "src/lib/index.vue",
        );
        let ctx = Ctx::default()
            .file("src/lib/index.vue", "<template><p/></template>")
            .node(file.clone());
        let mut reference = a_ref("~/lib", EdgeKind::Imports, "src/router.js");
        reference.language = Language::JavaScript;
        let r = VueResolver.resolve(&reference, &ctx).expect("resolves");
        assert_eq!(r.target_node_id, file.id);
        assert_eq!(r.confidence, 0.9);
        // A component's own import of it is the import resolver's.
        let reference = a_ref("~/lib", EdgeKind::Imports, "src/App.vue");
        assert!(VueResolver.resolve(&reference, &ctx).is_none());
    }

    #[test]
    fn resolve_alias_import_missing_file_none() {
        let ctx = Ctx::default();
        let reference = a_ref("@/nope", EdgeKind::Imports, "src/App.vue");
        assert!(VueResolver.resolve(&reference, &ctx).is_none());
    }

    #[test]
    fn resolve_alias_file_exists_but_no_nodes_none() {
        // File exists across all ext candidates but has no nodes -> None.
        let ctx = Ctx::default().file("src/empty.ts", "// nothing");
        let reference = a_ref("@/empty", EdgeKind::Imports, "src/App.vue");
        assert!(VueResolver.resolve(&reference, &ctx).is_none());
    }

    // -- resolve: component call --------------------------------------------

    #[test]
    fn resolve_component_ambiguous_returns_none() {
        // Two Button.vue files in different dirs, neither in the caller's dir.
        let a = mk_node(
            "component:x/Button.vue:Button:1",
            NodeKind::Component,
            "Button",
            "x/Button.vue",
        );
        let b = mk_node(
            "component:y/Button.vue:Button:1",
            NodeKind::Component,
            "Button",
            "y/Button.vue",
        );
        let ctx = Ctx::default()
            .file("x/Button.vue", "<template/>")
            .file("y/Button.vue", "<template/>")
            .node(a)
            .node(b);
        let reference = a_ref("Button", EdgeKind::Calls, "z/Page.vue");
        assert!(VueResolver.resolve(&reference, &ctx).is_none());
    }

    #[test]
    fn resolve_component_non_calls_kind_skipped() {
        // PascalCase but reference_kind is References, not Calls -> pattern 6 skips.
        let comp = mk_node(
            "component:src/Button.vue:Button:1",
            NodeKind::Component,
            "Button",
            "src/Button.vue",
        );
        let ctx = Ctx::default()
            .file("src/Button.vue", "<template/>")
            .node(comp);
        let reference = a_ref("Button", EdgeKind::References, "src/Page.vue");
        assert!(VueResolver.resolve(&reference, &ctx).is_none());
    }

    #[test]
    fn resolve_component_no_matching_vue_file_none() {
        let reference = a_ref("Missing", EdgeKind::Calls, "src/Page.vue");
        assert!(VueResolver.resolve(&reference, &Ctx::default()).is_none());
    }

    // -- extract: nuxt route / api / middleware -----------------------------

    #[test]
    fn extract_nuxt_catch_all_route() {
        let result = NuxtResolver
            .extract("app/pages/[...slug].vue", "", &test_extraction_context())
            .expect("extract");
        let route = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Route)
            .expect("route");
        assert_eq!(route.name, "/*slug");
    }

    #[test]
    fn extract_nuxt_optional_param_route() {
        let result = NuxtResolver
            .extract("app/pages/[[maybe]].vue", "", &test_extraction_context())
            .expect("extract");
        let route = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Route)
            .expect("route");
        assert_eq!(route.name, "/:maybe?");
    }

    #[test]
    fn extract_nuxt_nested_index_route_strips_index() {
        // `pages/users/index.vue` -> after_pages "users/index" -> strip /index -> "/users".
        let result = NuxtResolver
            .extract("app/pages/users/index.vue", "", &test_extraction_context())
            .expect("extract");
        let route = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Route)
            .expect("route");
        assert_eq!(route.name, "/users");
    }

    #[test]
    fn extract_api_route_strips_index_and_ext() {
        // An app in a subdirectory; extract_server_api_params_and_root_index
        // covers one at the repository root.
        let result = NuxtResolver
            .extract(
                "app/server/api/users/index.ts",
                "",
                &test_extraction_context(),
            )
            .expect("extract");
        let route = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Route)
            .expect("route");
        assert_eq!(route.name, "/api/users");
        assert_eq!(route.language, Language::TypeScript);
    }

    #[test]
    fn extract_middleware_node() {
        let result = NuxtResolver
            .extract("app/middleware/auth.ts", "", &test_extraction_context())
            .expect("extract");
        let mw = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Function)
            .expect("middleware");
        assert_eq!(mw.name, "auth");
        assert_eq!(mw.language, Language::TypeScript);
    }

    #[test]
    fn extract_non_route_file_yields_no_nodes() {
        let result = NuxtResolver
            .extract("src/plain.ts", "", &test_extraction_context())
            .expect("extract");
        assert!(result.nodes.is_empty());
    }

    #[test]
    fn extract_backslash_paths_normalized() {
        // Windows-style separators normalize so /pages/ still matches.
        let result = NuxtResolver
            .extract("app\\pages\\about.vue", "", &test_extraction_context())
            .expect("extract");
        let route = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Route)
            .expect("route");
        assert_eq!(route.name, "/about");
    }

    #[test]
    fn resolver_name_is_vue() {
        assert_eq!(VueResolver.name(), "vue");
    }

    /// Rewritten for upstream #2633: a script's `~/` import of a component
    /// named without `.vue` lands on the component's file, the one thing the
    /// import resolver does not find from a script.
    #[test]
    fn resolve_tilde_alias_of_a_component_named_without_vue_from_a_script() {
        let file = mk_node(
            "file:src/helpers/Fmt.vue",
            NodeKind::File,
            "Fmt.vue",
            "src/helpers/Fmt.vue",
        );
        let ctx = Ctx::default()
            .file("src/helpers/Fmt.vue", "<template><p/></template>")
            .node(file.clone());
        let mut reference = a_ref("~/helpers/Fmt", EdgeKind::Imports, "src/main.ts");
        reference.language = Language::TypeScript;
        let r = VueResolver.resolve(&reference, &ctx).expect("resolves");
        assert_eq!(r.target_node_id, file.id);
        assert_eq!(r.confidence, 0.9);
    }

    #[test]
    fn resolve_component_same_dir_wins_over_other_dirs() {
        // Two Button.vue files: one in the caller's dir, one elsewhere. The
        // same-dir match resolves even though the basename is ambiguous.
        let same_dir = mk_node(
            "component:z/Button.vue:Button:1",
            NodeKind::Component,
            "Button",
            "z/Button.vue",
        );
        let other = mk_node(
            "component:x/Button.vue:Button:1",
            NodeKind::Component,
            "Button",
            "x/Button.vue",
        );
        let ctx = Ctx::default()
            .file("z/Button.vue", "<template/>")
            .file("x/Button.vue", "<template/>")
            .node(same_dir.clone())
            .node(other);
        let reference = a_ref("Button", EdgeKind::Calls, "z/Page.vue");
        let r = VueResolver.resolve(&reference, &ctx).expect("resolves");
        assert_eq!(r.target_node_id, same_dir.id, "same-dir component wins");
        assert_eq!(r.confidence, 0.8);
    }

    #[test]
    fn resolve_component_unique_basename_resolves() {
        // A single matching Button.vue not in the caller's dir → unambiguous, so
        // it resolves.
        let comp = mk_node(
            "component:widgets/Button.vue:Button:1",
            NodeKind::Component,
            "Button",
            "widgets/Button.vue",
        );
        let ctx = Ctx::default()
            .file("widgets/Button.vue", "<template/>")
            .node(comp.clone());
        let reference = a_ref("Button", EdgeKind::Calls, "pages/Home.vue");
        let r = VueResolver.resolve(&reference, &ctx).expect("resolves");
        assert_eq!(r.target_node_id, comp.id);
    }

    #[test]
    fn resolve_component_matching_file_but_no_component_node_none() {
        // A Button.vue exists and is unique, but has no Component node → None.
        let ctx = Ctx::default().file("widgets/Button.vue", "<template/>");
        let reference = a_ref("Button", EdgeKind::Calls, "pages/Home.vue");
        assert!(VueResolver.resolve(&reference, &ctx).is_none());
    }

    #[test]
    fn extract_pages_dot_vue_api_and_middleware_use_vue_language() {
        // A `.vue` file under server/api and under middleware exercises the
        // Language::Vue arm of both extract branches.
        let api = NuxtResolver
            .extract("app/server/api/ping.vue", "", &test_extraction_context())
            .expect("extract");
        let api_route = api
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Route)
            .expect("api route");
        assert_eq!(api_route.name, "/api/ping");
        assert_eq!(api_route.language, Language::Vue);

        let mw = NuxtResolver
            .extract("app/middleware/guard.vue", "", &test_extraction_context())
            .expect("extract");
        let mw_node = mw
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Function)
            .expect("middleware");
        assert_eq!(mw_node.name, "guard");
        assert_eq!(mw_node.language, Language::Vue);
    }

    #[test]
    fn extract_top_level_pages_index_is_the_root_route() {
        // `pages/index.vue` is `/`, nested or at the repository root
        // (upstream #2130), and the route references its own component.
        for path in ["app/pages/index.vue", "pages/index.vue"] {
            let result = NuxtResolver
                .extract(path, "", &test_extraction_context())
                .expect("extract");
            let route = result
                .nodes
                .iter()
                .find(|n| n.kind == NodeKind::Route)
                .expect("route");
            assert_eq!(route.name, "/", "{path}");
            assert_eq!(route.id, format!("route:{path}:/:1"));
            let [reference] = result.references.as_slice() else {
                panic!("one reference: {:?}", result.references);
            };
            assert_eq!(reference.from_node_id, route.id);
            assert_eq!(reference.reference_name, "index");
            assert_eq!(reference.reference_kind, EdgeKind::Calls);
            assert_eq!(reference.language, Language::Vue);
        }
    }

    #[test]
    fn extract_server_api_params_and_root_index() {
        // `[id]` -> `:id`, `[...slug]` -> `*slug`, as a page's params are;
        // `server/api/index.ts` is `/api` (upstream #2130).
        for (path, name) in [
            ("server/api/users/[id].ts", "/api/users/:id"),
            ("server/api/files/[...path].ts", "/api/files/*path"),
            ("server/api/index.ts", "/api"),
        ] {
            let result = NuxtResolver
                .extract(path, "", &test_extraction_context())
                .expect("extract");
            let route = result
                .nodes
                .iter()
                .find(|n| n.kind == NodeKind::Route)
                .expect("route");
            assert_eq!(route.name, name, "{path}");
            assert!(result.references.is_empty(), "{path}");
        }
    }

    #[test]
    fn vue_no_longer_extracts_nuxt_routes() {
        // Nuxt's file routes are NuxtResolver's (upstream #2130).
        assert!(
            VueResolver
                .extract("app/pages/about.vue", "", &test_extraction_context())
                .is_none()
        );
    }

    #[test]
    fn nuxt_is_detected_by_its_dependencies_or_its_config() {
        let by_dep = Ctx::default().file("package.json", r#"{"dependencies":{"nuxt":"3"}}"#);
        assert!(NuxtResolver.detect(&by_dep));
        let by_config = Ctx::default().file("site/nuxt.config.ts", "export default {}");
        assert!(NuxtResolver.detect(&by_config));
        for name in ["nuxt.config.mjs", "nuxt.config.cts", "nuxt.config.js"] {
            assert!(
                NuxtResolver.detect(&Ctx::default().file(name, "")),
                "{name}"
            );
        }
        // A plain Vue app with a `pages/` folder is no Nuxt app.
        let plain = Ctx::default()
            .file(
                "package.json",
                r#"{"dependencies":{"vue":"3","vue-router":"4"}}"#,
            )
            .file("src/pages/List.vue", "<template/>")
            .file("docs/nuxt.config.md", "");
        assert!(!NuxtResolver.detect(&plain));
        assert_eq!(NuxtResolver.name(), "nuxt");
        assert_eq!(
            NuxtResolver.app_dependencies(),
            Some(&["nuxt", "nuxt3", "@nuxt/kit"][..])
        );
    }

    #[test]
    fn a_page_route_resolves_to_its_own_files_component() {
        let own = mk_node(
            "component:pages/index.vue",
            NodeKind::Component,
            "index",
            "pages/index.vue",
        );
        let other = mk_node(
            "component:components/index.vue",
            NodeKind::Component,
            "index",
            "components/index.vue",
        );
        let ctx = Ctx::default().node(own.clone()).node(other);
        let mut reference = a_ref("index", EdgeKind::Calls, "pages/index.vue");
        reference.from_node_id = "route:pages/index.vue:/:1".to_string();
        let resolved = NuxtResolver.resolve(&reference, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, own.id);
        assert_eq!(resolved.confidence, 0.95);
        assert_eq!(resolved.resolved_by, ResolvedBy::Framework);
        // Not from a route of its own file, or not a call: not a page's.
        let mut elsewhere = reference.clone();
        elsewhere.from_node_id = "route:pages/other.vue:/other:1".to_string();
        assert!(NuxtResolver.resolve(&elsewhere, &ctx).is_none());
        let mut prefix_only = reference.clone();
        prefix_only.from_node_id = "route:pages/index.vue.bak:/:1".to_string();
        assert!(NuxtResolver.resolve(&prefix_only, &ctx).is_none());
        let mut not_a_call = reference.clone();
        not_a_call.reference_kind = EdgeKind::References;
        assert!(NuxtResolver.resolve(&not_a_call, &ctx).is_none());
        let mut from_a_function = reference;
        from_a_function.from_node_id = "function:x".to_string();
        assert!(NuxtResolver.resolve(&from_a_function, &ctx).is_none());
    }

    #[test]
    fn ctx_trait_accessors_exercise_all_lookup_paths() {
        // Drive the MockContext lookup surface directly so its trait methods are
        // exercised (get_nodes_by_* / get_node_by_id / import mappings).
        let n = mk_node("var:a.ts:X:1", NodeKind::Variable, "X", "a.ts");
        let ctx = Ctx::default().file("a.ts", "const X=1;").node(n.clone());
        assert_eq!(ctx.get_nodes_by_name("X").len(), 1);
        assert_eq!(ctx.get_nodes_by_qualified_name("a.ts::X").len(), 1);
        assert_eq!(ctx.get_nodes_by_kind(NodeKind::Variable).len(), 1);
        assert_eq!(ctx.get_nodes_by_lower_name("x").len(), 1);
        assert_eq!(ctx.get_node_by_id(&n.id).as_ref(), Some(&n));
        assert!(ctx.get_import_mappings("a.ts", Language::Vue).is_empty());
        assert_eq!(ctx.get_project_root(), "/project");
        assert_eq!(ctx.get_all_files(), vec!["a.ts".to_string()]);
    }
}
