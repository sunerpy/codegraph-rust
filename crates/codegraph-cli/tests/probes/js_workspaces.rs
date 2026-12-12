//! JS/TS workspace members through the real pipeline: what the root
//! `package.json`'s `workspaces` and `pnpm-workspace.yaml` name. Ports
//! upstream's `workspace-outside-project.test.ts` (#3351) and
//! `workspace-nested-globs.test.ts` (#2638) at `461a5d87`; the member maps
//! those tests also read are unit tests of
//! `codegraph_resolve::workspace_packages`.

use std::path::{Path, PathBuf};

use crate::support::{self, Graph, Project, assert_edge, assert_no_edge};

const PAD: &str = "export function pad(s: string) { return s; }\n";
const RUN: &str = "import { pad } from 'left-pad2';\nexport function run() { return pad('x'); }\n";
const LEFT_PAD: &str = "{\"name\":\"left-pad2\",\"main\":\"index.ts\"}";

/// The targets of the `calls` edges leaving the nodes `source` matches, as
/// `name @ file`, sorted (upstream's `calleesOfRun`).
#[track_caller]
fn callees_of(graph: &Graph, source: &str) -> Vec<String> {
    let sources: Vec<&str> = graph
        .nodes_matching(source)
        .into_iter()
        .map(|node| node.id.as_str())
        .collect();
    assert!(
        !sources.is_empty(),
        "`{source}` matches no node\n{}",
        graph.report()
    );
    let mut callees: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && sources.contains(&edge.source.as_str()))
        .filter_map(|edge| graph.node(&edge.target))
        .map(|node| format!("{} @ {}", node.name, node.file_path))
        .collect();
    callees.sort();
    callees
}

/// The project `app` of upstream's layout, not yet indexed, and the folder
/// beside it, outside the project, where `sibling/` holds a package named
/// like the one the app imports.
fn app_beside_a_sibling(sibling_manifest: &str) -> (Project, PathBuf) {
    let project = Project::named("app");
    let beside = project
        .root()
        .parent()
        .expect("a project root has a parent")
        .to_path_buf();
    support::write_file(
        &beside,
        "sibling/package.json",
        sibling_manifest,
        support::base_mtime(),
    );
    support::write_file(&beside, "sibling/index.ts", PAD, support::base_mtime());
    (project, beside)
}

/// Each key of the project's `control_inputs:js` row naming a path outside
/// the project: an absolute one, which a reader that left the root records,
/// or one that climbs out.
#[track_caller]
fn control_inputs_outside(db: &Path) -> Vec<String> {
    let rows = support::project_metadata_with_prefix(db, "control_inputs:js");
    let [(_, row)] = rows.as_slice() else {
        panic!("one control_inputs:js row, got {rows:?}");
    };
    let row: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(row).expect("the row is a JSON object");
    row.keys()
        .filter(|key| {
            let path = key.strip_prefix("dir:").unwrap_or(key);
            Path::new(path).is_absolute()
                || path.starts_with('/')
                || path.split('/').any(|segment| segment == "..")
        })
        .cloned()
        .collect()
}

/// #3351 (the issue's layout): every way an entry can leave the project,
/// `../sibling`, `../*`, a path that climbs back out through a folder that
/// exists, the sibling's absolute path, a drive and a share, in the root
/// manifest and in `pnpm-workspace.yaml`, names no member. The import of
/// `left-pad2` stays an outside package's, so neither the call nor the
/// import binds the project's unrelated `pad` by name, and the JS kind's
/// control-input row records nothing outside the project: no manifest
/// outside it was read.
#[test]
fn pr3351_entries_that_leave_the_project_name_no_member() {
    let (project, beside) = app_beside_a_sibling(LEFT_PAD);
    let manifest = serde_json::json!({
        "name": "app",
        "workspaces": [
            "../sibling",
            "../*",
            "packages/../../sibling",
            beside.join("sibling").to_string_lossy(),
            "C:/outside",
            "C:outside",
            "//server/share",
            "\\\\server\\share",
        ],
        "dependencies": { "left-pad2": "^1.0.0" },
    })
    .to_string();
    let project = project
        .file("package.json", &manifest)
        .file("pnpm-workspace.yaml", "packages:\n  - '../sibling'\n")
        .file("packages/README.md", "members\n")
        .file("src/util.ts", PAD)
        .file("src/main.ts", RUN)
        .index();
    assert_eq!(
        callees_of(project.graph(), "function run"),
        Vec::<String>::new(),
        "{}",
        project.graph().report()
    );
    assert_no_edge!(project, "file:src/main.ts" => imports => "function pad @src/util.ts");
    assert_eq!(control_inputs_outside(&project.db()), Vec::<String>::new());
}

/// #3351: Yarn's object form (`{ "packages": ["../sibling"] }`) leaves the
/// project the same way and names no member.
#[test]
fn pr3351_yarns_object_form_names_no_member_outside_the_project() {
    let (project, _beside) = app_beside_a_sibling(LEFT_PAD);
    let manifest = serde_json::json!({
        "name": "app",
        "workspaces": { "packages": ["../sibling"] },
        "dependencies": { "left-pad2": "^1.0.0" },
    })
    .to_string();
    let project = project
        .file("package.json", &manifest)
        .file("src/util.ts", PAD)
        .file("src/main.ts", RUN)
        .index();
    assert_eq!(
        callees_of(project.graph(), "function run"),
        Vec::<String>::new(),
        "{}",
        project.graph().report()
    );
    assert_eq!(control_inputs_outside(&project.db()), Vec::<String>::new());
}

/// #3351: a member inside the project, named through `./packages/*`, stays
/// one beside an entry that leaves it, and the call through its import links
/// into it.
#[test]
fn pr3351_a_member_inside_the_project_is_kept_beside_an_entry_that_leaves_it() {
    let (project, _beside) = app_beside_a_sibling("{\"name\":\"outside-pkg\"}");
    let project = project
        .file(
            "package.json",
            "{\"name\":\"app\",\"workspaces\":[\"./packages/*\",\"../sibling\"]}",
        )
        .file("packages/left-pad2/package.json", LEFT_PAD)
        .file("packages/left-pad2/index.ts", PAD)
        .file("src/util.ts", PAD)
        .file("src/main.ts", RUN)
        .index();
    assert_eq!(
        callees_of(project.graph(), "function run"),
        ["pad @ packages/left-pad2/index.ts"],
        "{}",
        project.graph().report()
    );
    assert_edge!(
        project,
        "function run" => calls => "function pad @packages/left-pad2/index.ts",
        resolved_by = "import"
    );
}

/// #2638 ("a call through an import of a nested workspace member"): pnpm's
/// `packages/**/*` names a member two folders below `packages/`, and the
/// call through an import of it, under another name, links to the member's
/// function, as the file's import of the name does.
#[test]
fn pr2638_a_call_through_an_import_of_a_nested_member_links_to_it() {
    let project = Project::new()
        .file("package.json", "{\"name\":\"root\"}")
        .file(
            "pnpm-workspace.yaml",
            "packages:\n  - 'apps/*'\n  - 'packages/**/*'\n",
        )
        .file("apps/web/package.json", "{\"name\":\"@acme/web\"}")
        .file(
            "apps/web/src/main.ts",
            "import { fmt as format } from '@acme/utils';\nexport function main() {\n  return format('x');\n}\n",
        )
        .file(
            "packages/internal/utils/package.json",
            "{\"name\":\"@acme/utils\"}",
        )
        .file(
            "packages/internal/utils/index.ts",
            "export function fmt(s: string) {\n  return s.trim();\n}\n",
        )
        .index();
    assert_edge!(project, "function main" => calls => "function fmt @packages/internal/utils/index.ts");
    assert_edge!(project, "file:apps/web/src/main.ts" => imports => "function fmt @packages/internal/utils/index.ts");
    // Nothing else reaches it: the call, and the file's import of the name.
    let graph = project.graph();
    let fmt: Vec<&str> = graph
        .nodes_matching("function fmt")
        .into_iter()
        .map(|node| node.id.as_str())
        .collect();
    let mut callers: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind != "contains" && fmt.contains(&edge.target.as_str()))
        .map(|edge| format!("{} {}", edge.kind, graph.describe(&edge.source)))
        .collect();
    callers.sort();
    assert_eq!(
        callers,
        [
            "calls function main @apps/web/src/main.ts:2",
            "imports file:apps/web/src/main.ts",
        ],
        "{}",
        graph.report()
    );
}
