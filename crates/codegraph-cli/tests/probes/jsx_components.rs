//! Which definition a component name resolves to (upstream
//! `component-same-folder.test.ts`, `8bd55fa7` #3020, and
//! `jsx-child-disambiguation.test.ts`): the React, Vue and Astro resolvers
//! prefer the definitions in the referencing file's folder or a folder below
//! it, compared as whole folders, and a file at the project root has no
//! folder to prefer; a React tag the file declares itself renders that
//! declaration, never a namesake beside it, in tsx, jsx and JavaScript alike,
//! and so does a React Router route's layout its route file declares; and a
//! styled link wrapper whose name holds a `$` links like any other
//! (`6bd217a2` #2769, the React Router prefilter's half).

use super::support::{Graph, Project, assert_edge, assert_no_edge};

const REACT: &str = "{\"name\":\"app\",\"dependencies\":{\"react\":\"^18.0.0\"}}\n";
const SVELTE: &str = "{\"name\":\"app\",\"devDependencies\":{\"svelte\":\"^4.0.0\"}}\n";
const ASTRO: &str = "{\"name\":\"app\",\"dependencies\":{\"astro\":\"^4.0.0\"}}\n";
const VUE: &str = "{\"name\":\"app\",\"dependencies\":{\"vue\":\"^3.0.0\"}}\n";
const REACT_WIDGET: &str = "export function Widget(props: {}) { return null; }\n";

/// The files of the nodes named `name` that a framework resolver drew an
/// edge into, one entry per edge, sorted (upstream `frameworkPicks`).
fn framework_picks(graph: &Graph, name: &str) -> Vec<String> {
    let mut picks: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.resolved_by() == Some("framework"))
        .filter_map(|edge| graph.node(&edge.target))
        .filter(|target| target.name == name)
        .map(|target| target.file_path.clone())
        .collect();
    picks.sort();
    picks
}

/// The files a `jsx-render` edge out of the nodes named `parent` points
/// into, sorted (upstream `rendersFrom`).
fn renders_from(graph: &Graph, parent: &str) -> Vec<String> {
    let mut files: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| {
            edge.metadata.get("synthesizedBy").and_then(|v| v.as_str()) == Some("jsx-render")
                && graph
                    .node(&edge.source)
                    .is_some_and(|source| source.name == parent)
        })
        .filter_map(|edge| graph.node(&edge.target))
        .map(|target| target.file_path.clone())
        .collect();
    files.sort();
    files
}

/// Every `navigates` edge, as `source -> route (verb href)`, sorted.
fn navigations(graph: &Graph) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "navigates")
        .map(|edge| {
            let field = |key: &str| {
                edge.metadata
                    .get(key)
                    .and_then(|v| v.as_str())
                    .unwrap_or("?")
                    .to_string()
            };
            format!(
                "{} -> {} ({} {})",
                graph
                    .node(&edge.source)
                    .map_or("?", |node| node.name.as_str()),
                graph
                    .node(&edge.target)
                    .map_or("?", |node| node.name.as_str()),
                field("navMethod"),
                field("href"),
            )
        })
        .collect();
    out.sort();
    out
}

/// A project of `package` and `files`.
fn project(package: &str, files: &[(&str, &str)]) -> Project {
    files.iter().fold(
        Project::new().file("package.json", package),
        |project, (path, text)| project.file(path, text),
    )
}

// ----- component-same-folder.test.ts (8bd55fa7, #3020) ---------------------
//
// Its first test, the `inReferencingFolder` helper's unit test, is the shared
// helper's own (`frameworks/component_folder.rs`).

/// "React: a sibling folder that only starts with the same name is not the
/// folder": two definitions, neither in `src/ui/`, leave the framework
/// nothing to choose by.
#[test]
fn pr3020_react_a_sibling_folder_that_only_starts_with_the_same_name_is_not_the_folder() {
    let project = project(
        REACT,
        &[
            (
                "src/ui/Card.tsx",
                "export function Card() {\n  return Widget({});\n}\n",
            ),
            ("src/ui-kit/Widget.tsx", REACT_WIDGET),
            ("lib/Widget.tsx", REACT_WIDGET),
        ],
    )
    .index();
    let graph = project.graph();
    assert_eq!(
        framework_picks(graph, "Widget"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
}

/// "React: the folder itself, and a folder below it, still come first".
#[test]
fn pr3020_react_the_folder_itself_and_a_folder_below_it_still_come_first() {
    let project = project(
        REACT,
        &[
            (
                "src/ui/Card.tsx",
                "export function Card() {\n  return Widget({});\n}\n",
            ),
            (
                "src/ui/Banner.tsx",
                "export function Banner() {\n  return Field({});\n}\n",
            ),
            ("src/ui-kit/Widget.tsx", REACT_WIDGET),
            ("src/ui/Widget.tsx", REACT_WIDGET),
            (
                "src/ui/forms/Field.tsx",
                "export function Field(props: {}) { return null; }\n",
            ),
            (
                "lib/Field.tsx",
                "export function Field(props: {}) { return null; }\n",
            ),
        ],
    )
    .index();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        framework_picks(graph, "Widget"),
        ["src/ui/Widget.tsx"],
        "{report}"
    );
    assert_eq!(
        framework_picks(graph, "Field"),
        ["src/ui/forms/Field.tsx"],
        "{report}"
    );
}

/// "React: a file at the project root does not take whichever definition
/// comes first".
#[test]
fn pr3020_react_a_root_file_does_not_take_whichever_definition_comes_first() {
    let project = project(
        REACT,
        &[
            (
                "App.tsx",
                "export function App() {\n  return Panel({});\n}\n",
            ),
            (
                "src/a/Panel.tsx",
                "export function Panel(props: {}) { return null; }\n",
            ),
            (
                "src/b/Panel.tsx",
                "export function Panel(props: {}) { return null; }\n",
            ),
        ],
    )
    .index();
    let graph = project.graph();
    assert_eq!(
        framework_picks(graph, "Panel"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
}

/// "Svelte: a sibling folder that only starts with the same name is not the
/// folder" (Svelte already compared the folder whole).
#[test]
fn pr3020_svelte_a_sibling_folder_that_only_starts_with_the_same_name_is_not_the_folder() {
    let project = project(
        SVELTE,
        &[
            (
                "src/ui/mount.ts",
                "export function mount() {\n  return Widget({});\n}\n",
            ),
            ("src/ui-kit/Widget.svelte", "<span>kit</span>\n"),
            ("lib/Widget.svelte", "<span>lib</span>\n"),
        ],
    )
    .index();
    let graph = project.graph();
    assert_eq!(
        framework_picks(graph, "Widget"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
}

/// "Astro: a sibling folder that only starts with the same name is not the
/// folder".
#[test]
fn pr3020_astro_a_sibling_folder_that_only_starts_with_the_same_name_is_not_the_folder() {
    let project = project(
        ASTRO,
        &[
            (
                "src/ui/Card.astro",
                "---\n---\n<div>\n  <Widget />\n</div>\n",
            ),
            ("src/ui-kit/Widget.astro", "---\n---\n<span>kit</span>\n"),
            ("lib/Widget.astro", "---\n---\n<span>lib</span>\n"),
        ],
    )
    .index();
    let graph = project.graph();
    assert_eq!(
        framework_picks(graph, "Widget"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
}

/// "Vue: a sibling folder that only starts with the same name is not the
/// folder".
#[test]
fn pr3020_vue_a_sibling_folder_that_only_starts_with_the_same_name_is_not_the_folder() {
    let project = project(
        VUE,
        &[
            (
                "src/ui/mount.ts",
                "export function mount() {\n  return Widget({});\n}\n",
            ),
            (
                "src/ui-kit/Widget.vue",
                "<template><span>kit</span></template>\n",
            ),
            ("lib/Widget.vue", "<template><span>lib</span></template>\n"),
        ],
    )
    .index();
    let graph = project.graph();
    assert_eq!(
        framework_picks(graph, "Widget"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
}

// ----- several definitions in one tier link none ---------------------------

/// Two definitions in the referencing file's folder, or below it, leave the
/// framework nothing to choose by, whichever of them the index lists first:
/// each tree is tried with the definitions' paths in both sort orders. The
/// Svelte resolver already did so.
#[test]
fn several_definitions_in_the_folder_link_none_in_either_order() {
    for (first, second) in [
        ("src/ui/Widget.tsx", "src/ui/forms/Widget.tsx"),
        ("src/ui/forms/Widget.tsx", "src/ui/Widget.tsx"),
        ("src/ui/a/Widget.tsx", "src/ui/b/Widget.tsx"),
        ("src/ui/b/Widget.tsx", "src/ui/a/Widget.tsx"),
    ] {
        let project = project(
            REACT,
            &[
                (
                    "src/ui/Card.tsx",
                    "export function Card() {\n  return <Widget />;\n}\n",
                ),
                (first, REACT_WIDGET),
                (
                    second,
                    "\nexport function Widget(props: {}) { return null; }\n",
                ),
                ("lib/Widget.tsx", REACT_WIDGET),
            ],
        )
        .index();
        let graph = project.graph();
        assert_eq!(
            framework_picks(graph, "Widget"),
            Vec::<String>::new(),
            "{first} then {second}\n{}",
            graph.report()
        );
    }
}

/// Two definitions in component folders (`/components/`, `/pages/`, …) and
/// none in the referencing file's folder: React has nothing to choose by.
#[test]
fn several_definitions_in_component_folders_link_none() {
    for (first, second) in [
        ("src/components/a/Badge.tsx", "src/components/b/Badge.tsx"),
        ("src/components/b/Badge.tsx", "src/components/a/Badge.tsx"),
    ] {
        let project = project(
            REACT,
            &[
                (
                    "app/screens/Home.tsx",
                    "export function Home() {\n  return <Badge />;\n}\n",
                ),
                (first, "export function Badge() { return null; }\n"),
                (second, "\nexport function Badge() { return null; }\n"),
                (
                    "lib/Badge.tsx",
                    "export function Badge() { return null; }\n",
                ),
            ],
        )
        .index();
        let graph = project.graph();
        assert_eq!(
            framework_picks(graph, "Badge"),
            Vec::<String>::new(),
            "{first} then {second}\n{}",
            graph.report()
        );
    }
}

/// Two `Widget.vue` in the folder of the file that names it link none.
#[test]
fn several_vue_definitions_in_the_folder_link_none() {
    let project = project(
        VUE,
        &[
            (
                "src/ui/mount.ts",
                "export function mount() {\n  return Widget({});\n}\n",
            ),
            (
                "src/ui/a/Widget.vue",
                "<template><span>a</span></template>\n",
            ),
            (
                "src/ui/b/Widget.vue",
                "<template><span>b</span></template>\n",
            ),
        ],
    )
    .index();
    let graph = project.graph();
    assert_eq!(
        framework_picks(graph, "Widget"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
}

/// Two `Widget.astro` in the folder of the page that renders it link none,
/// and one in the folder links though another is elsewhere.
#[test]
fn astro_takes_the_one_definition_of_the_folder() {
    let project = project(
        ASTRO,
        &[
            (
                "src/ui/Card.astro",
                "---\n---\n<div>\n  <Widget />\n</div>\n",
            ),
            ("src/ui/a/Widget.astro", "---\n---\n<span>a</span>\n"),
            ("src/ui/b/Widget.astro", "---\n---\n<span>b</span>\n"),
            ("src/ui-kit/Pill.astro", "---\n---\n<span>kit</span>\n"),
            ("src/ui/Pill.astro", "---\n---\n<span>own</span>\n"),
            ("src/ui/Row.astro", "---\n---\n<div>\n  <Pill />\n</div>\n"),
        ],
    )
    .index();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        framework_picks(graph, "Widget"),
        Vec::<String>::new(),
        "{report}"
    );
    assert_eq!(
        framework_picks(graph, "Pill"),
        ["src/ui/Pill.astro"],
        "{report}"
    );
}

// ----- the file's own declaration first (X16, OD-B67) -----------------------

/// `jsx-child-disambiguation.test.ts`: "prefers a component declared in the
/// same file over a same-named import elsewhere" (the decoy sorts first).
#[test]
fn a_tag_prefers_a_component_declared_in_the_same_file() {
    let project = project(
        REACT,
        &[
            (
                "a-decoy/pill.tsx",
                "export function Pill() { return <span>decoy</span>; }\n",
            ),
            (
                "toolbar.tsx",
                "function Pill() { return <span>local</span>; }\nexport function Toolbar() { return <div><Pill /></div>; }\n",
            ),
        ],
    )
    .index();
    let graph = project.graph();
    assert_eq!(
        renders_from(graph, "Toolbar"),
        ["toolbar.tsx"],
        "{}",
        graph.report()
    );
}

/// `src/ui/Toolbar.<extension>` declares `Pill`, which renders itself for its
/// nested items, and renders it; `src/ui/Pill.<extension>`, which sorts
/// first, declares another `Pill`. Both tags render the file's own: name
/// matching settles `Toolbar`'s, a same-file declaration, while `Pill`'s
/// own tag names the function it is written in, which name matching cannot
/// tell from a namesake, and there React's component rules decide.
#[track_caller]
fn the_own_declaration_wins_over_a_namesake_beside_it(extension: &str) {
    let toolbar = format!("src/ui/Toolbar.{extension}");
    let decoy = format!("src/ui/Pill.{extension}");
    let project = project(
        REACT,
        &[
            (
                decoy.as_str(),
                "export function Pill() {\n  return <span>decoy</span>;\n}\n",
            ),
            (
                toolbar.as_str(),
                "function Pill({ items }) {\n  return <span>{items.map((item) => <Pill items={item.items} />)}</span>;\n}\n\nexport function Toolbar() {\n  return <div><Pill items={[]} /></div>;\n}\n",
            ),
        ],
    )
    .index();
    let graph = project.graph();
    let report = graph.report();
    let own = format!("function Pill @{toolbar}");
    let other = format!("function Pill @{decoy}");
    assert_edge!(graph, "function Toolbar" => references => &own);
    assert_no_edge!(graph, "function Toolbar" => references => &other);
    assert_no_edge!(graph, &own => references => &other);
    assert_eq!(renders_from(graph, "Toolbar"), [toolbar], "{report}");
    assert_eq!(
        renders_from(graph, "Pill"),
        Vec::<String>::new(),
        "{report}"
    );
}

#[test]
fn x16_a_tsx_tag_renders_the_component_its_file_declares() {
    the_own_declaration_wins_over_a_namesake_beside_it("tsx");
}

#[test]
fn x16_a_jsx_tag_renders_the_component_its_file_declares() {
    the_own_declaration_wins_over_a_namesake_beside_it("jsx");
}

#[test]
fn x16_a_javascript_tag_renders_the_component_its_file_declares() {
    the_own_declaration_wins_over_a_namesake_beside_it("js");
}

/// A class component the file declares is its own too, wherever the
/// namesake is.
#[test]
fn x16_a_tag_renders_the_class_its_file_declares() {
    for decoy in [
        "src/ui/Panel.tsx",
        "src/ui/a/Panel.tsx",
        "src/ui/z/Panel.tsx",
    ] {
        let project = project(
            REACT,
            &[
                (decoy, "export function Panel() {\n  return <i />;\n}\n"),
                (
                    "src/ui/Page.tsx",
                    "class Panel extends React.Component {\n  render() { return <b />; }\n}\n\nexport function Page() {\n  return <main><Panel /></main>;\n}\n",
                ),
            ],
        )
        .index();
        let graph = project.graph();
        let other = format!("function Panel @{decoy}");
        assert_edge!(graph, "function Page" => references => "class Panel @src/ui/Page.tsx");
        assert_no_edge!(graph, "function Page" => references => &other);
        assert_eq!(
            renders_from(graph, "Page"),
            ["src/ui/Page.tsx"],
            "{decoy}\n{}",
            graph.report()
        );
    }
}

/// A file whose only `Option` is a type alias it declares: its `<Option />`
/// is not another file's component (upstream `if (own.length > 0) return
/// null`). Name matching takes the file's alias here as well; the resolver's
/// own test holds the rule where it alone decides.
#[test]
fn x16_a_name_the_file_declares_as_no_component_takes_no_component() {
    let project = project(
        REACT,
        &[
            (
                "src/ui/Option.tsx",
                "export function Option() {\n  return <li />;\n}\n",
            ),
            (
                "src/ui/Select.tsx",
                "type Option = { label: string };\n\nexport function Select() {\n  return <ul><Option /></ul>;\n}\n",
            ),
        ],
    )
    .index();
    let graph = project.graph();
    assert_eq!(
        framework_picks(graph, "Option"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
}

// ----- a route's layout its route file declares ------------------------------

const REACT_ROUTER: &str =
    "{\"name\":\"app\",\"dependencies\":{\"react\":\"^18.0.0\",\"react-router-dom\":\"^6.0.0\"}}\n";

/// A route file that renders its `/` route inside `<Shell />`; `shell` is
/// what it declares as `Shell`.
fn route_file(shell: &str) -> String {
    format!(
        "import {{ BrowserRouter, Routes, Route, Outlet }} from 'react-router-dom';\nimport Home from './pages/Home';\n\n{shell}\n\nexport default function App() {{\n  return (\n    <BrowserRouter>\n      <Routes>\n        <Route element={{<Shell />}}>\n          <Route path=\"/\" element={{<Home />}} />\n        </Route>\n      </Routes>\n    </BrowserRouter>\n  );\n}}\n"
    )
}

/// The `layout: true` edges, as `route -> target`, sorted.
fn layouts(graph: &Graph) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.metadata.get("layout").and_then(|v| v.as_bool()) == Some(true))
        .map(|edge| {
            let target = graph.node(&edge.target).map_or_else(
                || "?".to_string(),
                |node| format!("{} {} @{}", node.kind, node.name, node.file_path),
            );
            format!(
                "{} -> {target}",
                graph
                    .node(&edge.source)
                    .map_or("?", |node| node.name.as_str()),
            )
        })
        .collect();
    out.sort();
    out
}

/// The route file `routes` beside `src/components/Shell.tsx`, which
/// declares another `Shell`, and the page under the layout.
fn layout_project(routes: &str, shell: &str) -> Project {
    let text = route_file(shell);
    project(
        REACT_ROUTER,
        &[
            (routes, text.as_str()),
            (
                "src/components/Shell.tsx",
                "export function Shell() { return null; }\n",
            ),
            (
                "src/pages/Home.tsx",
                "export default function Home() { return <h1>Home</h1>; }\n",
            ),
        ],
    )
}

/// A route file that declares its layout function renders its route inside
/// it, never inside the namesake below its folder, whether the route file is
/// listed before that namesake (`src/App.tsx`) or after it
/// (`src/routes.tsx`). No name match follows a `layout:` reference, so the
/// resolver's answer is the edge.
#[test]
fn a_route_renders_inside_the_layout_its_file_declares() {
    for routes in ["src/App.tsx", "src/routes.tsx"] {
        let project = layout_project(
            routes,
            "function Shell() {\n  return <div><Outlet /></div>;\n}",
        )
        .index();
        let graph = project.graph();
        assert_eq!(
            layouts(graph),
            [format!("/ -> function Shell @{routes}")],
            "{routes}\n{}",
            graph.report()
        );
    }
}

/// A route file whose only `Shell` is a type alias it declares renders its
/// route inside no other file's `Shell`, as its tags take none.
#[test]
fn a_layout_name_the_route_file_declares_as_no_component_takes_no_component() {
    for routes in ["src/App.tsx", "src/routes.tsx"] {
        let project = layout_project(routes, "type Shell = { title: string };").index();
        let graph = project.graph();
        assert_eq!(
            layouts(graph),
            Vec::<String>::new(),
            "{routes}\n{}",
            graph.report()
        );
    }
}

// ----- the React Router prefilter escapes a wrapper's name (#2769) ---------

/// `const Nav$Link = styled(Link)`: the file's own `<Nav$Link to="/about">`
/// is a link. The prefilter wrote the wrapper's name into its pattern as it
/// is, so a `$` in it matched nothing and the file was skipped.
#[test]
fn pr2769_a_styled_link_wrapper_with_a_dollar_in_its_name_links() {
    let project = project(
        "{\"name\":\"app\",\"dependencies\":{\"react\":\"*\",\"react-router-dom\":\"^6.0.0\",\"styled-components\":\"*\"}}\n",
        &[
            (
                "src/App.tsx",
                "import { BrowserRouter, Routes, Route } from 'react-router-dom';\nimport Home from './Home';\nimport About from './About';\n\nexport default function App() {\n  return (\n    <BrowserRouter>\n      <Routes>\n        <Route path=\"/\" element={<Home />} />\n        <Route path=\"/about\" element={<About />} />\n      </Routes>\n    </BrowserRouter>\n  );\n}\n",
            ),
            (
                "src/Home.tsx",
                "export default function Home() { return <h1>Home</h1>; }\n",
            ),
            (
                "src/About.tsx",
                "export default function About() { return <h1>About</h1>; }\n",
            ),
            (
                "src/Nav.tsx",
                "import { Link } from 'react-router-dom';\nimport styled from 'styled-components';\n\nconst Nav$Link = styled(Link)`\n  color: red;\n`;\n\nexport function Nav() {\n  return <Nav$Link to=\"/about\">About</Nav$Link>;\n}\n",
            ),
            (
                "src/Menu.tsx",
                "import { Link } from 'react-router-dom';\nimport styled from 'styled-components';\n\nconst Link$ = styled(Link)`\n  color: blue;\n`;\n\nexport function Menu() {\n  return <Link$ to=\"/\">Home</Link$>;\n}\n",
            ),
        ],
    )
    .index();
    let graph = project.graph();
    assert_eq!(
        navigations(graph),
        ["Menu -> / (link /)", "Nav -> /about (link /about)"],
        "{}",
        graph.report()
    );
}
