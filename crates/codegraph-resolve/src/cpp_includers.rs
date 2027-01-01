//! Which files include a C or C++ file: the files whose `#include` names it,
//! then the files that include those, out to the translation units (upstream
//! #2421 `cppIncluders`).
//!
//! Read from the `import` node extraction mints for every `#include`, each
//! resolved by the import resolver as the graph's include edge is, so
//! "includes" here is the include edge a reader sees. The test-suite rule asks
//! it whether a C or C++ file named like a test is part of a reference's
//! translation unit after all: protobuf's conformance framework lives in
//! `conformance/conformance_test.h`, which the suites and runners include.
//!
//! The walk starts from the included file, not from the reference's: a
//! handful of such files are asked about, by references from many files, and
//! a file nothing includes costs one map lookup. Every answer is a pure
//! function of the indexed files, so evaluation order cannot reach the output.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};

use crate::import_resolver::resolve_via_import;
use crate::types::{RefView, ResolutionContext};

/// The files whose C or C++ `#include` spells the name or the stem of one of
/// `paths`, with every file including those, directly or through other
/// includes (W7-27): a file that comes or goes at such a path, or gains or
/// loses its nodes across `max_file_size`, can change which file that
/// include takes or what it reads, and with it whether a call in any of
/// those translation units is a macro expansion (`c_macro_visibility`).
/// Empty when the index holds no function-like macro, since the walk then
/// decides no call. Sorted.
pub(crate) fn include_walk_dependents(
    paths: &[String],
    context: &dyn ResolutionContext,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if paths.is_empty()
        || !context
            .get_nodes_by_kind_shared(NodeKind::Constant)
            .iter()
            .any(|node| crate::c_macro_visibility::is_define_constant(node))
    {
        return out;
    }
    // The walk enters a file only through an include spelling its name or
    // its stem (the includer's own directory, the import resolver's
    // extension candidates, or the one indexed file of that name), so the
    // files whose include spells a member's name or stem, followed upward,
    // hold every translation unit that can reach one of `paths`. No
    // include's resolution is checked: one the walk finds only by its name
    // resolves no include edge (production lists no include directories).
    let mut graph = CppIncluders::default();
    let mut queue: Vec<String> = paths.to_vec();
    while let Some(member) = queue.pop() {
        let spellings: BTreeSet<String> = [file_name(&member), file_stem(&member)]
            .into_iter()
            .map(str::to_string)
            .collect();
        for spelled in &spellings {
            for include in graph.includes_named(spelled, context) {
                if out.insert(include.file.clone()) {
                    queue.push(include.file);
                }
            }
        }
    }
    out
}

/// One `#include` directive, as its import node records it.
#[derive(Clone)]
struct Include {
    id: String,
    /// The path as written: `conformance/conformance_test.h`.
    spec: String,
    file: String,
    language: Language,
    line: i64,
    column: i64,
}

impl Include {
    fn of(node: &Node) -> Self {
        Self {
            id: node.id.clone(),
            spec: node.name.clone(),
            file: node.file_path.clone(),
            language: node.language,
            line: node.start_line,
            column: node.start_column,
        }
    }
}

fn is_c_family(language: Language) -> bool {
    matches!(language, Language::C | Language::Cpp)
}

/// The last `/` or `\` segment of a path.
pub(crate) fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// A file name without its last extension (`conformance_test` of
/// `conformance/conformance_test.h`).
pub(crate) fn file_stem(path: &str) -> &str {
    let name = file_name(path);
    match name.rfind('.') {
        Some(dot) if dot > 0 => &name[..dot],
        _ => name,
    }
}

/// The per-pass include graph, filled on demand.
#[derive(Default)]
pub(crate) struct CppIncluders {
    /// Every C / C++ `#include`, by the file name it spells (`a/b.h` → `b.h`).
    by_name: Option<HashMap<String, Vec<Include>>>,
    /// Import node id → the indexed file its `#include` names (`None`: none).
    targets: HashMap<String, Option<String>>,
    /// File → the files that include it, directly or through other includes.
    includers: HashMap<String, Arc<BTreeSet<String>>>,
}

impl CppIncluders {
    /// The includes spelling `name`.
    fn includes_named(&mut self, name: &str, context: &dyn ResolutionContext) -> Vec<Include> {
        let by_name = self.by_name.get_or_insert_with(|| {
            let mut by_name: HashMap<String, Vec<Include>> = HashMap::new();
            for node in context.get_nodes_by_kind_shared(NodeKind::Import) {
                if is_c_family(node.language) {
                    by_name
                        .entry(file_name(&node.name).to_string())
                        .or_default()
                        .push(Include::of(&node));
                }
            }
            by_name
        });
        by_name.get(name).cloned().unwrap_or_default()
    }

    /// The indexed file an `#include` names, the way its include edge
    /// resolves it.
    fn included_file(
        &mut self,
        include: &Include,
        context: &dyn ResolutionContext,
    ) -> Option<String> {
        if let Some(hit) = self.targets.get(&include.id) {
            return hit.clone();
        }
        let reference = RefView {
            row_id: None,
            from_node_id: include.id.clone(),
            reference_name: include.spec.clone(),
            reference_kind: EdgeKind::Imports,
            line: include.line,
            column: include.column,
            file_path: include.file.clone(),
            language: include.language,
            is_function_ref: false,
            reference_subkind: None,
        };
        let file = resolve_via_import(&reference, context)
            .and_then(|resolved| context.get_node_by_id_shared(&resolved.target_node_id))
            .filter(|target| target.kind == NodeKind::File)
            .map(|target| target.file_path.clone());
        self.targets.insert(include.id.clone(), file.clone());
        file
    }

    /// The file [`Self::includers`] follows `include` to: the one its
    /// include edge names, when that file's name or stem is the name the
    /// include spells, as the walk looks includes up.
    fn walked_file(
        &mut self,
        include: &Include,
        context: &dyn ResolutionContext,
    ) -> Option<String> {
        let file = self.included_file(include, context)?;
        let spelled = file_name(&include.spec);
        (file_name(&file) == spelled || file_stem(&file) == spelled).then_some(file)
    }

    /// The indexed file the `#include` an import node records names.
    pub(crate) fn included_file_of(
        &mut self,
        include: &Node,
        context: &dyn ResolutionContext,
    ) -> Option<String> {
        (include.kind == NodeKind::Import && is_c_family(include.language))
            .then(|| self.included_file(&Include::of(include), context))
            .flatten()
    }

    /// Every file that includes `file_path`, directly or through the files
    /// that include it: the translation units (and headers) it is part of.
    pub(crate) fn includers(
        &mut self,
        file_path: &str,
        context: &dyn ResolutionContext,
    ) -> Arc<BTreeSet<String>> {
        if let Some(hit) = self.includers.get(file_path) {
            return Arc::clone(hit);
        }
        let mut found = BTreeSet::new();
        let mut queue = vec![file_path.to_string()];
        let mut at = 0;
        while at < queue.len() {
            let target = queue[at].clone();
            at += 1;
            let name = file_name(&target).to_string();
            // `#include "foo"` can name `foo.h`: the include resolver tries
            // extensions.
            let mut spellings = vec![name.clone()];
            if let Some(dot) = name.rfind('.').filter(|&dot| dot > 0) {
                spellings.push(name[..dot].to_string());
            }
            for spelled in spellings {
                for include in self.includes_named(&spelled, context) {
                    if include.file == file_path || found.contains(&include.file) {
                        continue;
                    }
                    if self.walked_file(&include, context).as_deref() != Some(target.as_str()) {
                        continue;
                    }
                    found.insert(include.file.clone());
                    queue.push(include.file);
                }
            }
        }
        let found = Arc::new(found);
        self.includers
            .insert(file_path.to_string(), Arc::clone(&found));
        found
    }
}

/// [`CppIncluders::includers`]' walk read forward, by the same edges: which
/// of several declarations of a class a caller's member lookup reads is the
/// one the walk finds its file among the includers of (`cpp_members`), so a
/// sync that asks what an include change may move reads these.
#[derive(Default)]
pub struct CppIncludeWalk(CppIncluders);

impl CppIncludeWalk {
    /// What each C/C++ `#include` of `file` spells, with the file the walk
    /// follows it to, for those it follows, in node order.
    pub fn walked_includes(
        &mut self,
        file: &str,
        context: &dyn ResolutionContext,
    ) -> Vec<(String, String)> {
        let mut walked = Vec::new();
        for node in context.get_nodes_in_file_shared(file) {
            if node.kind == NodeKind::Import && is_c_family(node.language) {
                let include = Include::of(&node);
                if let Some(to) = self.0.walked_file(&include, context) {
                    walked.push((include.spec, to));
                }
            }
        }
        walked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read forward, the walk's edges take a file to exactly the files whose
    /// [`CppIncluders::includers`] hold it: through an include of the
    /// includer's own folder, of the project root, of a header by its stem,
    /// past one spelling a folder holding no such file, and not through one
    /// a `tsconfig` path maps to a file of another name, which the include
    /// edge names and the walk does not look up.
    #[test]
    fn the_walk_read_forward_reaches_what_includers_finds() {
        let files = [
            (
                "config/settings.h",
                "namespace ns {\nclass Settings {};\n}\n",
            ),
            ("a/holder.h", "namespace ns {\nclass Holder {};\n}\n"),
            ("b/holder.h", "namespace ns {\nclass Holder {};\n}\n"),
            ("holder.h", "namespace ns {\nclass Root {};\n}\n"),
            ("src/holder.h", "#include \"cfg\"\n"),
            (
                "src/mid.h",
                "#include \"holder.h\"\n#include \"a/holder.h\"\n",
            ),
            (
                "top.h",
                "#include \"src/mid.h\"\n#include \"zz/holder.h\"\n#include \"b/holder\"\n#include \"holder.h\"\n",
            ),
            ("impl.cc", "#include \"top.h\"\n"),
        ];
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("cg-cpp-includers-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&root).expect("mkdir");
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{"compilerOptions":{"paths":{"cfg":["config/settings.h"]}}}"#,
        )
        .expect("write tsconfig");
        let mut store = codegraph_store::Store::open(&root.join("index.db")).expect("open store");
        for (path, text) in files {
            let file = root.join(path);
            std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
            std::fs::write(&file, text).expect("write");
            let result = codegraph_extract::extract_file(&root, path).expect("extract");
            let language = result
                .nodes
                .iter()
                .find(|node| node.kind == NodeKind::File)
                .map_or(Language::Cpp, |node| node.language);
            store
                .upsert_file(&codegraph_core::types::FileRecord {
                    path: path.to_string(),
                    content_hash: "fixture".to_string(),
                    language,
                    size: 0,
                    modified_at: 0,
                    indexed_at: 0,
                    node_count: result.nodes.len() as i64,
                    errors: result.errors,
                    generated: false,
                })
                .expect("upsert file");
            store.upsert_nodes(&result.nodes).expect("upsert nodes");
        }
        let context = crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let mut walk = CppIncludeWalk::default();
        let mut includers = CppIncluders::default();
        let reach = |from: &str, walk: &mut CppIncludeWalk| {
            let mut reached = BTreeSet::new();
            let mut queue = vec![from.to_string()];
            while let Some(path) = queue.pop() {
                for (_, to) in walk.walked_includes(&path, &context) {
                    if to != from && reached.insert(to.clone()) {
                        queue.push(to);
                    }
                }
            }
            reached
        };
        let reaches: Vec<(&str, BTreeSet<String>)> = files
            .iter()
            .map(|(path, _)| (*path, reach(path, &mut walk)))
            .collect();
        for (to, _) in files {
            let found = includers.includers(to, &context);
            let reaching: BTreeSet<String> = reaches
                .iter()
                .filter(|(from, reached)| *from != to && reached.contains(to))
                .map(|(from, _)| from.to_string())
                .collect();
            assert_eq!(*found, reaching, "the files including {to}");
        }
        // Each shape is there: the alias names its file, and the walk
        // leaves it.
        let alias = context
            .get_nodes_in_file_shared("src/holder.h")
            .into_iter()
            .find(|node| node.kind == NodeKind::Import)
            .expect("the alias include");
        assert_eq!(
            includers.included_file_of(&alias, &context).as_deref(),
            Some("config/settings.h")
        );
        assert_eq!(walk.walked_includes("src/holder.h", &context), Vec::new());
        assert_eq!(
            walk.walked_includes("top.h", &context),
            [
                ("src/mid.h".to_string(), "src/mid.h".to_string()),
                ("b/holder".to_string(), "b/holder.h".to_string()),
                ("holder.h".to_string(), "holder.h".to_string()),
            ]
        );
        assert_eq!(
            walk.walked_includes("src/mid.h", &context),
            [
                ("holder.h".to_string(), "src/holder.h".to_string()),
                ("a/holder.h".to_string(), "a/holder.h".to_string()),
            ]
        );
        drop(store);
        let _ = std::fs::remove_dir_all(&root);
    }
}
