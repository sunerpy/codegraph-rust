//! A JSX tag whose name a binding around it holds renders that binding, never
//! a same-named component of another file:
//!
//! - a name the parent component destructures, from a value or its props,
//!   or a name a function around the parent binds, renders only a component
//!   that function declares inside itself (upstream
//!   `jsx-child-disambiguation.test.ts`, `24ea3c54` #2676); a rename's key, a
//!   default value, a type literal, an object argument and a `require()` or
//!   `import()` declaration bind nothing;
//! - so does a name the file destructures at its top, outside every brace
//!   (`22d420ec` #2677), but not a top-level `require()`, a top-level
//!   callback's parameter or another function's local;
//! - a name an anonymous callback the file holds (a test's) declares before
//!   the tag, in a block around it, is that callback's local
//!   (`jsx-render-outside-function.test.ts`, `63476df6` #2611, its 07; its
//!   other cases are the tags outside every function, ported as guards).
//!
//! Upstream's separate projects share one here where their names do not
//! meet, each in the directories upstream wrote; a case whose decoy only
//! name matching reaches has a project of its own.

use super::support::{Graph, Project};

const REACT: &str = "{\"dependencies\":{\"react\":\"^18.0.0\"}}";

/// `name file:line` of each node a `jsx-render` edge out of a node named
/// `parent` points at, sorted (upstream `renders`).
fn renders(graph: &Graph, parent: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| is_jsx_render(edge))
        .filter(|edge| {
            graph
                .node(&edge.source)
                .is_some_and(|source| source.name == parent)
        })
        .filter_map(|edge| graph.node(&edge.target))
        .map(|target| format!("{} {}:{}", target.name, target.file_path, target.start_line))
        .collect();
    out.sort();
    out
}

/// Every `jsx-render` edge out of a node of a file under `dir`, as `kind:name@file
/// -> name@file`, sorted (upstream `jsx-render-outside-function`'s
/// `renders`).
fn renders_under(graph: &Graph, dir: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| is_jsx_render(edge))
        .filter_map(|edge| Some((graph.node(&edge.source)?, graph.node(&edge.target)?)))
        .filter(|(source, _)| source.file_path.starts_with(dir))
        .map(|(source, target)| {
            format!(
                "{}:{}@{} -> {}@{}",
                source.kind, source.name, source.file_path, target.name, target.file_path
            )
        })
        .collect();
    out.sort();
    out
}

fn is_jsx_render(edge: &super::support::EdgeRow) -> bool {
    edge.metadata.get("synthesizedBy").and_then(|v| v.as_str()) == Some("jsx-render")
}

/// A project of `files` beside a React `package.json`.
fn project(files: &[(&str, &str)]) -> Project {
    files.iter().fold(
        Project::new().file("package.json", REACT),
        |project, (path, text)| project.file(path, text),
    )
}

// ----- jsx-child-disambiguation.test.ts (24ea3c54 #2676, 22d420ec #2677) ---
//
// Its `:328`, `:488` and `:520` cases meet in no name, nor do `:389` and
// `:427`: two projects.

/// The `:328`, `:488` and `:520` cases' files.
const CHILD_FILES_A: &[(&str, &str)] = &[
    // :328
    (
        "packages/excalidraw/components/WelcomeScreen.tsx",
        "export default function WelcomeScreen() {\n  return <div />;\n}\n",
    ),
    (
        "examples/app/sidebar/ExampleSidebar.tsx",
        "export function Sidebar() {\n  return <aside />;\n}\n",
    ),
    (
        "examples/blog/header.tsx",
        "export function Header() {\n  return <header />;\n}\n",
    ),
    (
        "examples/blog/footer.tsx",
        "export function Footer() {\n  return <footer />;\n}\n",
    ),
    (
        "shared/glyph.tsx",
        "export function Glyph() {\n  return <i />;\n}\n",
    ),
    (
        "shared/icon.tsx",
        "export function Icon() {\n  return <svg />;\n}\n",
    ),
    (
        "shared/panel.tsx",
        "export function Panel() {\n  return <section />;\n}\n",
    ),
    // excalidraw's example app takes the library as a prop and renders its
    // parts, in the component and in a function nested in it.
    (
        "examples/app/ExampleApp.tsx",
        "export default function ExampleApp({ excalidrawLib }) {\n  const { WelcomeScreen, exportToSvg, Sidebar } = excalidrawLib;\n  const renderSidebar = () => {\n    return <Sidebar name=\"custom\" />;\n  };\n  return <div><WelcomeScreen />{renderSidebar()}</div>;\n}\n",
    ),
    // refine's layout renders the parts its props hand in.
    (
        "examples/app/Layout.tsx",
        "export const Layout = ({ children, Header, Footer }) => {\n  return (\n    <div>\n      {Header && <Header />}\n      {children}\n      {Footer && <Footer />}\n    </div>\n  );\n};\n",
    ),
    // A rename's target, a pattern nested in a parameter's, an array pattern.
    (
        "examples/app/Nav.tsx",
        "import * as React from 'react';\n\nexport function Nav({ items, slots: { Panel } }) {\n  const [Icon] = React.useState(null);\n  return (\n    <ul>\n      {items.map(({ icon: Glyph, label }) => <li key={label}><Glyph /><Icon /></li>)}\n      <Panel />\n    </ul>\n  );\n}\n",
    ),
    // :488
    (
        "examples/finefoods/title.tsx",
        "export function Title() {\n  return <h1 />;\n}\n",
    ),
    (
        "examples/crm/text.tsx",
        "export function Text() {\n  return <span />;\n}\n",
    ),
    // refine's pages take antd's typography parts once, at the top.
    (
        "examples/blog/show.tsx",
        "import { Typography } from 'antd';\n\nconst { Title, Text } = Typography;\n\nexport function PostShow({ post }) {\n  return (\n    <div>\n      <Title level={5}>Title</Title>\n      <Text>{post.title}</Text>\n    </div>\n  );\n}\n\nexport function Summary() {\n  function Text({ children }) {\n    return <p>{children}</p>;\n  }\n  return <Text>summary</Text>;\n}\n",
    ),
    // :520
    (
        "app/legacy.tsx",
        "export function Legacy() {\n  return <div />;\n}\n",
    ),
    (
        "app/badge.tsx",
        "export function Badge() {\n  return <b />;\n}\n",
    ),
    (
        "app/chart.tsx",
        "export function Chart() {\n  return <canvas />;\n}\n",
    ),
    (
        "app/page.jsx",
        "const { Legacy } = require('./legacy');\n\n[1].forEach(({ Badge }) => Badge);\n\nfunction helper(props) {\n  const { Chart } = props;\n  return Chart;\n}\n\nexport function Page() {\n  return <div><Legacy /><Badge /><Chart />{helper}</div>;\n}\n",
    ),
];

/// "renders nothing for a name the parent destructures from a value or its
/// props" (`:328`), "renders nothing for a name the file destructures at its
/// top, unless a function declares it inside itself" (`:488`) and "still
/// renders the component for a top-level require, a top-level callback's
/// parameter or another function's local" (`:520`).
#[test]
fn pr2676_pr2677_a_destructured_name_renders_only_what_its_scope_declares() {
    let project = project(CHILD_FILES_A).index();
    let graph = project.graph();
    let none: Vec<String> = Vec::new();
    // :328
    assert_eq!(renders(graph, "ExampleApp"), none, "{}", graph.report());
    assert_eq!(renders(graph, "renderSidebar"), none, "{}", graph.report());
    assert_eq!(renders(graph, "Layout"), none, "{}", graph.report());
    assert_eq!(renders(graph, "Nav"), none, "{}", graph.report());
    // :488
    assert_eq!(renders(graph, "PostShow"), none, "{}", graph.report());
    assert_eq!(
        renders(graph, "Summary"),
        ["Text examples/blog/show.tsx:15"],
        "{}",
        graph.report()
    );
    // :520
    assert_eq!(
        renders(graph, "Page"),
        [
            "Badge app/badge.tsx:1",
            "Chart app/chart.tsx:1",
            "Legacy app/legacy.tsx:1"
        ],
        "{}",
        graph.report()
    );
}

/// The `:389` and `:427` cases' files.
const CHILD_FILES_B: &[(&str, &str)] = &[
    // :389
    (
        "a-decoy/icon.tsx",
        "export function Icon() {\n  return <svg />;\n}\n",
    ),
    (
        "a-decoy/item.tsx",
        "export function StyledItem() {\n  return <li />;\n}\n",
    ),
    (
        "a-decoy/cell.tsx",
        "export function Cell() {\n  return <td />;\n}\n",
    ),
    (
        "app/menu.tsx",
        "export function Menu({ items }) {\n  const Icon = items[0].icon;\n  const renderItem = (item) => <li key={item.id}><Icon /></li>;\n  return <ul>{items.map(renderItem)}</ul>;\n}\n\nexport function Tree({ nodes }) {\n  const StyledItem = ({ label }) => <li>{label}</li>;\n  const renderNode = (node) => <StyledItem key={node.id} label={node.label} />;\n  return <ul>{nodes.map(renderNode)}</ul>;\n}\n",
    ),
    // The callback's `Cell` is its own; the tag below it renders the
    // component the table declares.
    (
        "app/table.tsx",
        "export function Table({ rows, columns }) {\n  function Cell({ value }) {\n    return <td>{value}</td>;\n  }\n  const titles = columns.map(({ Cell, title }) => title);\n  return <table>{rows.map((row) => <tr key={row.id}><Cell value={row.value} /></tr>)}</table>;\n}\n",
    ),
    // :427
    (
        "app/footer.tsx",
        "export function Footer() {\n  return <footer />;\n}\n",
    ),
    (
        "app/fallback.tsx",
        "export function Fallback() {\n  return <div />;\n}\n",
    ),
    (
        "app/badge.tsx",
        "export function Badge() {\n  return <b />;\n}\n",
    ),
    (
        "app/legacy.tsx",
        "export function Legacy() {\n  return <div />;\n}\n",
    ),
    (
        "app/chart.tsx",
        "export function Chart() {\n  return <canvas />;\n}\n",
    ),
    (
        "app/Card.tsx",
        "import { Footer } from './footer';\nimport { Fallback } from './fallback';\nimport { Badge } from './badge';\n\nexport function Card({ parts, Slot = Fallback }) {\n  const { Footer: CustomFooter } = parts;\n  return (\n    <div>\n      <Footer />\n      <Fallback />\n      <Slot />\n    </div>\n  );\n}\n\nexport function Tag({ label }: { label: string, badge: Badge }) {\n  return <Badge>{label}</Badge>;\n}\n\nexport function Note(props: { badge: Badge }) {\n  return <Badge />;\n}\n\nexport function Shell({ render }) {\n  return render({ Footer }) ?? <Footer />;\n}\n",
    ),
    // A destructured require or import binds the module's own export.
    (
        "app/legacy-page.jsx",
        "function LegacyPage() {\n  const { Legacy } = require('./legacy');\n  return <Legacy />;\n}\n\nasync function renderChart() {\n  const { Chart } = await import('./chart');\n  return <Chart />;\n}\n\nmodule.exports = { LegacyPage, renderChart };\n",
    ),
];

/// "renders nothing for a name a function around the parent binds, unless
/// that function declares it" (`:389`) and "still renders the component for
/// a rename's key, a default value, a type literal, an object argument or a
/// require" (`:427`).
#[test]
fn pr2676_a_name_a_function_around_binds_renders_only_what_it_declares() {
    let project = project(CHILD_FILES_B).index();
    let graph = project.graph();
    // :389
    assert_eq!(
        renders(graph, "renderItem"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
    assert_eq!(
        renders(graph, "renderNode"),
        ["StyledItem app/menu.tsx:8"],
        "{}",
        graph.report()
    );
    assert_eq!(
        renders(graph, "Table"),
        ["Cell app/table.tsx:2"],
        "{}",
        graph.report()
    );
    // :427
    assert_eq!(
        renders(graph, "Card"),
        ["Fallback app/fallback.tsx:1", "Footer app/footer.tsx:1"],
        "{}",
        graph.report()
    );
    assert_eq!(renders(graph, "Tag"), ["Badge app/badge.tsx:1"]);
    assert_eq!(renders(graph, "Note"), ["Badge app/badge.tsx:1"]);
    assert_eq!(renders(graph, "Shell"), ["Footer app/footer.tsx:1"]);
    assert_eq!(renders(graph, "LegacyPage"), ["Legacy app/legacy.tsx:1"]);
    assert_eq!(renders(graph, "renderChart"), ["Chart app/chart.tsx:1"]);
}

/// The plan's `c55efeef` probe (`b50-b51-jsx-destructured`): a component's
/// destructured props and a name the function or the file destructures
/// from a library link no namesake, by reference or by render; a wrapper
/// component's render function (`memo(({ Slot }) => …)`) destructures for
/// its component too; a name a component destructures and also declares
/// inside itself renders that declaration.
#[test]
fn b50_b51_destructured_tags_link_no_namesake() {
    let project = project(&[
        (
            "src/Layout.tsx",
            "const { Text } = Typography\nexport const Card = ({ Header, Footer }) => <div><Header /><Footer /></div>\nexport function Layout() {\n  const { Title } = Typography\n  return <div><Title /><Text /></div>\n}\n",
        ),
        (
            "src/other/parts.tsx",
            "export function Header() { return null }\nexport function Footer() { return null }\nexport function Title() { return null }\nexport function Text() { return null }\nexport function Slot() { return null }\nexport function Row() { return null }\n",
        ),
        (
            "src/Panel.tsx",
            "import { memo } from 'react';\nexport const Panel = memo(({ Slot }) => <div><Slot /></div>);\nexport function Grid({ Row }) {\n  function Row() {\n    return <tr />;\n  }\n  return <table><Row /></table>;\n}\n",
        ),
    ])
    .index();
    let graph = project.graph();
    for parent in ["Card", "Layout", "Panel"] {
        assert_eq!(
            renders(graph, parent),
            Vec::<String>::new(),
            "{parent}\n{}",
            graph.report()
        );
    }
    for (from, name) in [
        ("function Card", "Header"),
        ("function Card", "Footer"),
        ("function Layout", "Title"),
        ("function Layout", "Text"),
        ("component Panel", "Slot"),
    ] {
        graph.assert_no_edge(
            from,
            "references",
            &format!("function {name} @src/other/parts.tsx"),
        );
    }
    assert_eq!(
        renders(graph, "Grid"),
        ["Row src/Panel.tsx:4"],
        "{}",
        graph.report()
    );
}

// ----- jsx-render-outside-function.test.ts (63476df6 #2611) -----------------
//
// Its 07 has a project of its own: its decoy is reached by name only, and
// the other cases' `Card`s would make the name ambiguous. The other cases
// import their components, each in its own directory.

/// Upstream's `CARD`.
const CARD: &str = "export function Card() { return <div>card</div>; }\nexport function Icon() { return <svg />; }\nexport function Cell() { return <td />; }\n";

/// "does not link a name a test callback binds itself" (07).
#[test]
fn pr2611_a_name_a_test_callback_binds_renders_nothing() {
    let project = project(&[
        ("src/Card.tsx", CARD),
        (
            "src/Card.test.tsx",
            "import { it, vi } from \"vitest\";\nimport { render } from \"@testing-library/react\";\nit(\"renders a stub\", () => {\n  const Card = vi.fn(() => null);\n  render(<Card />);\n});\n",
        ),
    ])
    .index();
    let graph = project.graph();
    assert_eq!(
        renders_under(graph, ""),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
    graph.assert_no_edge(
        "file:src/Card.test.tsx",
        "references",
        "function Card @src/Card.tsx",
    );
}

/// A callback's local holds only in its block: a second test's tag keeps
/// the import (KEEP-RUST: upstream reads every line the file owns for the
/// declaration); a callback's parameter is its local too (upstream reads
/// only `const`, `let` and `var`); a component a callback declares inside
/// itself is no other file's namesake.
#[test]
fn a_test_callbacks_local_holds_in_its_block() {
    let project = project(&[
        (
            "src/Tile.tsx",
            "export function Tile() { return <div>tile</div>; }\nexport function Chip() { return <i />; }\nexport function Pane() { return <p />; }\n",
        ),
        (
            "src/Tile.test.tsx",
            "import { it, vi } from \"vitest\";\nimport { render } from \"@testing-library/react\";\nimport { Tile } from \"./Tile\";\nit(\"stubs\", () => {\n  const Tile = vi.fn(() => null);\n  render(<Tile />);\n});\nit(\"renders\", () => {\n  render(<Tile />);\n});\n",
        ),
        (
            "src/Chip.test.tsx",
            "import { it } from \"vitest\";\nimport { render } from \"@testing-library/react\";\n[1].forEach((Chip) => {\n  render(<Chip />);\n});\nit(\"declares\", () => {\n  function Pane() { return null; }\n  render(<Pane />);\n});\n",
        ),
    ])
    .index();
    let graph = project.graph();
    // The stub's tag (line 6) links nothing; the second test's (line 9)
    // the import.
    let mut lines: Vec<Option<i64>> = graph
        .edges_matching(
            "file:src/Tile.test.tsx",
            "references",
            "function Tile @src/Tile.tsx",
        )
        .iter()
        .map(|edge| edge.line)
        .collect();
    lines.sort();
    assert_eq!(lines, [Some(9)], "{}", graph.report());
    assert_eq!(
        renders_under(graph, "src/Tile.test"),
        ["file:Tile.test.tsx@src/Tile.test.tsx -> Tile@src/Tile.tsx"],
        "{}",
        graph.report()
    );
    let into_tile: Vec<String> = renders_under(graph, "src/Chip.test")
        .into_iter()
        .filter(|edge| edge.ends_with("@src/Tile.tsx"))
        .collect();
    assert_eq!(into_tile, Vec::<String>::new(), "{}", graph.report());
    for name in ["Chip", "Pane"] {
        graph.assert_no_edge(
            "file:src/Chip.test.tsx",
            "references",
            &format!("function {name} @src/Tile.tsx"),
        );
    }
}

/// `line -> file:line` of each `references` edge out of `file`'s file node
/// to a node named `name`, by line.
fn file_tag_links(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let mut out: Vec<(i64, String)> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "references")
        .filter_map(|edge| Some((edge, graph.node(&edge.source)?, graph.node(&edge.target)?)))
        .filter(|(_, source, target)| {
            source.kind == "file" && source.file_path == file && target.name == name
        })
        .map(|(edge, _, target)| {
            let line = edge.line.unwrap_or(0);
            (
                line,
                format!("{line} -> {}:{}", target.file_path, target.start_line),
            )
        })
        .collect();
    out.sort();
    out.into_iter().map(|(_, link)| link).collect()
}

/// A line like `{busy && <b>Loading</b>}</div>` hides its `}` from the
/// scope readers (the closing tag's `/` reads as a regular expression's
/// start), so they lose the file's blocks from there on, and a file whose
/// braces do not balance has no block reading a tag outside every function
/// trusts: a route table's lazy page, an entry's `render(<App />)` and a
/// second test's tag of an imported component render what they resolve to.
#[test]
fn a_file_whose_braces_the_readers_lose_keeps_its_owned_tags() {
    let stub = "import { it, vi } from \"vitest\";\nimport { render } from \"@testing-library/react\";\nimport { Card } from \"./Card\";\nconst flag = true;\nit(\"stub\", () => {\n  %STUB%\n  render(<div>{flag && <p>x</p>}<Card /></div>);\n});\nit(\"real\", () => {\n  render(<Card />);\n});\n";
    let project = Project::new()
        .file(
            "package.json",
            "{\"dependencies\":{\"react\":\"^18.0.0\",\"react-dom\":\"^18.0.0\",\"react-router-dom\":\"^6.0.0\"}}",
        )
        .file(
            "src/pages/Home.tsx",
            "export default function Home() { return <div />; }\n",
        )
        .file(
            "src/routes.tsx",
            "import { lazy } from 'react';\nexport function Fallback({ busy }) {\n  return <div>{busy && <b>Loading</b>}</div>;\n}\nconst Home = lazy(() => import('./pages/Home'));\nexport const routes = [{ path: '/', element: <Home /> }];\n",
        )
        .file(
            "src/App.tsx",
            "export default function App() { return <div />; }\n",
        )
        .file(
            "src/main.tsx",
            "import { lazy } from 'react';\nimport { createRoot } from 'react-dom/client';\nexport function Banner({ on }) {\n  return <div>{on && <b>x</b>}</div>;\n}\nconst App = lazy(() => import('./App'));\ncreateRoot(document.body).render(<App />);\n",
        )
        .file(
            "src/Card.tsx",
            "export function Card() { return <div>card</div>; }\n",
        )
        .file(
            "src/Card.test.tsx",
            &stub.replace("%STUB%", "function Card() { return null; }"),
        )
        .file(
            "src/Stub.test.tsx",
            &stub.replace("%STUB%", "const Card = vi.fn(() => null);"),
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        renders_under(graph, "src/routes"),
        ["constant:routes@src/routes.tsx -> Home@src/pages/Home.tsx"],
        "{}",
        graph.report()
    );
    assert_eq!(
        renders_under(graph, "src/main"),
        ["file:main.tsx@src/main.tsx -> App@src/App.tsx"],
        "{}",
        graph.report()
    );
    // The second test's tag (line 10) renders the import, never the first
    // test's stub. The stub's own tag (line 7) keeps what the base reads.
    for file in ["src/Card.test.tsx", "src/Stub.test.tsx"] {
        let links = file_tag_links(graph, file, "Card");
        assert!(
            links.contains(&"10 -> src/Card.tsx:1".to_string()),
            "{file}: {links:?}\n{}",
            graph.report()
        );
        assert!(
            links.iter().all(|link| link.ends_with("src/Card.tsx:1")),
            "{file}: {links:?}"
        );
    }
}

/// Misreads whose hidden braces cancel: a closing tag's `/` that reads as a
/// regular expression's start (`{flag && <p>x</p>}<Card /`) or an
/// apostrophe in JSX text that reads as a string to the line's end
/// (`<b>Don't</b>}`) hides a `}`, a later one hides a `{` (`</span>{on &&
/// <em>`, `It's {on && (`), and the file balances with every block between
/// them shifted. No block reading of such a file is trusted: a second
/// test's tag and a route table's lazy page render what they resolve to,
/// and a pattern the shift moves to the file's top binds nothing there.
#[test]
fn misreads_whose_hidden_braces_cancel_keep_the_owned_tags() {
    let test = "import { it } from 'vitest';\nimport { render } from '@testing-library/react';\nimport { Card } from './Card';\nit('stub', () => {\n  function Card() { return null; }\n  %STUB_TAG%\n});\nit('real', () => {\n  render(<Card />);\n});\nit('label', () => {\n%LABEL%\n});\n";
    let project = Project::new()
        .file(
            "package.json",
            "{\"dependencies\":{\"react\":\"^18.0.0\",\"react-dom\":\"^18.0.0\",\"react-router-dom\":\"^6.0.0\"}}",
        )
        .file(
            "src/Card.tsx",
            "export function Card() { return <div>card</div>; }\n",
        )
        .file("src/Title.tsx", "export function Title() { return <h1 />; }\n")
        .file(
            "src/pages/Home.tsx",
            "export default function Home() { return <div />; }\n",
        )
        .file(
            "src/regex.test.tsx",
            &test
                .replace("%STUB_TAG%", "render(<div>{flag && <p>x</p>}<Card /></div>);")
                .replace(
                    "%LABEL%",
                    "  render(<label><span>a</span>{on && <em>*</em>}</label>);",
                ),
        )
        .file(
            "src/quote.test.tsx",
            &test
                .replace("%STUB_TAG%", "render(<div>{flag && <b>Don't</b>}<Card /></div>);")
                .replace(
                    "%LABEL%",
                    "  render(\n    <p>\n      It's {on && (\n        <b>x</b>\n      )}\n    </p>\n  );",
                ),
        )
        .file(
            "src/routes.tsx",
            "import { lazy } from 'react';\nexport function Fallback({ busy }) {\n  return <div>{busy && <b>Loading</b>}</div>;\n}\nconst Home = lazy(() => import('./pages/Home'));\nexport const routes = [{ path: '/', element: <Home /> }];\nexport function Label({ text, required }) {\n  return <label><span>{text}</span>{required && <em>*</em>}</label>;\n}\n",
        )
        .file(
            "src/Show.tsx",
            "import { Title } from './Title';\nexport function Label({ on, parts }) {\n  const node = (\n    <p>\n      It's {on && (\n        <b>x</b>\n      )}\n    </p>\n  );\n  const { Title } = parts;\n  return <div>{node}<Title /><p>Don't</p></div>; }\nexport function Page() {\n  return <Title />;\n}\n",
        )
        .index();
    let graph = project.graph();
    for file in ["src/regex.test.tsx", "src/quote.test.tsx"] {
        let links = file_tag_links(graph, file, "Card");
        assert!(
            links.contains(&"9 -> src/Card.tsx:1".to_string()),
            "{file}: {links:?}\n{}",
            graph.report()
        );
        assert!(
            links.iter().all(|link| link.ends_with("src/Card.tsx:1")),
            "{file}: {links:?}"
        );
    }
    assert_eq!(
        renders_under(graph, "src/routes"),
        ["constant:routes@src/routes.tsx -> Home@src/pages/Home.tsx"],
        "{}",
        graph.report()
    );
    graph.assert_edge(
        "function Page",
        "references",
        "function Title @src/Title.tsx",
        None,
    );
}

/// A self-closing tag whose last attribute is an expression (`<Icon
/// size={2} />`, `<Icon {...p} />`) has its `/` read as a regular
/// expression's start, the expression running to the line's next `/`: one
/// such line hides a `}` (`{flag && <Icon size={2} />}</div>`), a later one
/// a `{` (`<Icon size={2} /> {on && <em>*</em>}`), or the other way round,
/// and the file balances with every block between them shifted. No block
/// reading of such a file is trusted: a second test's tag and a route
/// table's lazy page render what they resolve to, and a pattern the shift
/// moves to the file's top binds nothing there.
#[test]
fn misreads_of_a_self_closing_tag_keep_the_owned_tags() {
    let project = Project::new()
        .file(
            "package.json",
            "{\"dependencies\":{\"react\":\"^18.0.0\",\"react-dom\":\"^18.0.0\",\"react-router-dom\":\"^6.0.0\"}}",
        )
        .file(
            "src/Card.tsx",
            "export function Card() { return <div>card</div>; }\n",
        )
        .file(
            "src/Icon.tsx",
            "export function Icon({ size }: { size: number }) { return <i>{size}</i>; }\n",
        )
        .file("src/Title.tsx", "export function Title() { return <h1 />; }\n")
        .file(
            "src/pages/Home.tsx",
            "export default function Home() { return <div>home</div>; }\n",
        )
        .file(
            "src/c.test.tsx",
            "import { it } from 'vitest';\nimport { render } from '@testing-library/react';\nimport { Card } from './Card';\nimport { Icon } from './Icon';\nit('stub', () => {\n  function Card() { return null; }\n  render(<div>{flag && <Icon size={2} />}</div>);\n  render(<Card />);\n});\nit('real', () => {\n  render(<Card />);\n});\nit('label', () => {\n  const on = true;\n  render(<p><Icon size={2} /> {on && <em>*</em>}</p>);\n});\n",
        )
        .file(
            "src/m.test.tsx",
            "import { it } from 'vitest';\nimport { render } from '@testing-library/react';\nimport { Card } from './Card';\nimport { Icon } from './Icon';\nit('stub', () => {\n  const Card = () => <b />;\n  render(<ul>{items.map((i) => <Icon key={i} {...p} />)}</ul>);\n  render(<Card />);\n});\nit('real', () => {\n  render(<Card />);\n});\nit('label', () => {\n  render(<p><Icon {...p} /> {on && <em>*</em>}</p>);\n});\n",
        )
        .file(
            "src/routes.tsx",
            "import { lazy } from 'react';\nimport { Icon } from './Icon';\nexport function Fallback({ busy }: { busy: boolean }) {\n  return <div>{busy && <Icon size={2} />}</div>;\n}\nconst Home = lazy(() => import('./pages/Home'));\nexport const routes = [{ path: 'home', element: <Home /> }];\nexport function Label({ text, required }: { text: string; required: boolean }) {\n  return <label><Icon size={1} /> {required && <em>*</em>}</label>;\n}\n",
        )
        .file(
            "src/Show.tsx",
            "import { Title } from './Title';\nimport { Icon } from './Icon';\nexport function Label({ on, parts }) {\n  const head = <p><Icon size={1} /> {on && <b>x</b>}</p>;\n  const { Title } = parts;\n  const tail = <div>{on && <Icon size={2} />}</div>;\n  return <div>{head}{tail}<Title /></div>;\n}\nexport function Page() {\n  return <Title />;\n}\n",
        )
        .index();
    let graph = project.graph();
    for file in ["src/c.test.tsx", "src/m.test.tsx"] {
        let links = file_tag_links(graph, file, "Card");
        assert!(
            links.contains(&"11 -> src/Card.tsx:1".to_string()),
            "{file}: {links:?}\n{}",
            graph.report()
        );
        assert!(
            links.iter().all(|link| link.ends_with("src/Card.tsx:1")),
            "{file}: {links:?}"
        );
    }
    assert!(
        renders_under(graph, "src/routes")
            .contains(&"constant:routes@src/routes.tsx -> Home@src/pages/Home.tsx".to_string()),
        "{}",
        graph.report()
    );
    graph.assert_edge(
        "function Page",
        "references",
        "function Title @src/Title.tsx",
        None,
    );
}

/// Two tests that each declare a stub of the name: each tag renders the
/// stub of its own test, whichever way the stub is declared, never the
/// first test's stub.
#[test]
fn each_tests_stub_holds_in_its_own_block() {
    let tests = "import { it } from \"vitest\";\nimport { render } from \"@testing-library/react\";\nimport { Card } from \"./Card\";\nit(\"first\", () => {\n  %FIRST%\n  render(<Card />);\n});\nit(\"second\", () => {\n  %SECOND%\n  render(<Card />);\n});\n";
    let project = project(&[
        (
            "src/Card.tsx",
            "export function Card() { return <div>card</div>; }\n",
        ),
        (
            "src/two.test.tsx",
            &tests
                .replace("%FIRST%", "const Card = () => <i />;")
                .replace("%SECOND%", "const Card = () => <b />;"),
        ),
        (
            "src/fn.test.tsx",
            &tests
                .replace("%FIRST%", "function Card() { return <i />; }")
                .replace("%SECOND%", "function Card() { return <b />; }"),
        ),
    ])
    .index();
    let graph = project.graph();
    for file in ["src/two.test.tsx", "src/fn.test.tsx"] {
        assert_eq!(
            file_tag_links(graph, file, "Card"),
            [format!("6 -> {file}:5"), format!("10 -> {file}:9")],
            "{file}\n{}",
            graph.report()
        );
    }
}

/// A tag renders only a stub the binding in force declares itself: not an
/// earlier test's stub inside the block that binding holds through, not a
/// nested function's own component of the name, not an object's property
/// function; a binding that declares no node of its own (a `let` assigned
/// later, a `vi.fn()`) renders nothing.
#[test]
fn a_tags_stub_is_one_its_binding_in_force_declares() {
    let project = project(&[
        (
            "src/Card.tsx",
            "export function Card() { return <div>card</div>; }\n",
        ),
        (
            "src/q.test.tsx",
            "import { describe, it } from 'vitest';\nimport { render } from '@testing-library/react';\nimport { Card } from './Card';\ndescribe('d', () => {\n  it('a', () => {\n    const Card = () => <b />;\n    render(<Card />);\n  });\n  const Card = () => <i />;\n  it('b', () => {\n    render(<Card />);\n  });\n});\n",
        ),
        (
            "src/l.test.tsx",
            "import { beforeEach, describe, it } from 'vitest';\nimport { render } from '@testing-library/react';\nimport { Card } from './Card';\ndescribe('d', () => {\n  let Card: any;\n  it('a', () => {\n    function Card() { return <b />; }\n    render(<Card />);\n  });\n  beforeEach(async () => {\n    Card = (await import('./Card')).Card;\n  });\n  it('b', () => {\n    render(<Card />);\n  });\n});\n",
        ),
        (
            "src/o.test.tsx",
            "import { it, vi } from 'vitest';\nimport { render } from '@testing-library/react';\nimport { Card } from './Card';\nit('mocked', () => {\n  const Card = vi.fn();\n  const fixtures = { Card: () => <b /> };\n  render(<Card />);\n});\n",
        ),
        (
            "src/n.test.tsx",
            "import { it, vi } from 'vitest';\nimport { render } from '@testing-library/react';\nimport { Card } from './Card';\nit('mocked', () => {\n  const Card = vi.fn();\n  const helper = () => {\n    function Card() { return <b />; }\n    return <Card />;\n  };\n  render(<Card />);\n});\n",
        ),
    ])
    .index();
    let graph = project.graph();
    for (file, want) in [
        (
            "src/q.test.tsx",
            vec!["7 -> src/q.test.tsx:6", "11 -> src/q.test.tsx:9"],
        ),
        ("src/l.test.tsx", vec!["8 -> src/l.test.tsx:7"]),
        ("src/o.test.tsx", vec![]),
        ("src/n.test.tsx", vec![]),
    ] {
        assert_eq!(
            file_tag_links(graph, file, "Card"),
            want,
            "{file}\n{}",
            graph.report()
        );
    }
}

/// A stub whose binding wraps a named function (`const Probe =
/// React.forwardRef(function Probe(props, ref) {…})`, `memo(function Row()
/// {…})`) renders that function: the binding's value declares it, though
/// its node starts inside the value.
#[test]
fn a_tags_stub_is_the_function_its_bindings_value_wraps() {
    let project = project(&[
        (
            "src/Probe.tsx",
            "export function Probe() { return <i />; }\nexport function Row() { return <tr />; }\n",
        ),
        (
            "src/w.test.tsx",
            "import React, { memo } from 'react';\nimport { describe, it } from 'vitest';\nimport { render } from '@testing-library/react';\nimport { Probe, Row } from './Probe';\ndescribe('d', () => {\n  const Probe = React.forwardRef<HTMLButtonElement, React.ComponentProps<'button'>>(\n    function Probe(props, ref) {\n      return <button type=\"button\" ref={ref} {...props} />;\n    },\n  );\n  const Row = memo(function Row() { return <tr />; });\n  it('a', () => {\n    render(<Probe />);\n    render(<Row />);\n  });\n});\n",
        ),
    ])
    .index();
    let graph = project.graph();
    assert_eq!(
        file_tag_links(graph, "src/w.test.tsx", "Probe"),
        ["13 -> src/w.test.tsx:7"],
        "{}",
        graph.report()
    );
    assert_eq!(
        file_tag_links(graph, "src/w.test.tsx", "Row"),
        ["14 -> src/w.test.tsx:11"],
        "{}",
        graph.report()
    );
}

/// Without semicolons, a binding whose value ends a line with a type
/// argument list's `>` (`vi.fn() as unknown as FC<{}>`, `satisfies
/// FC<{}>`) or a non-null `!` ends there: the next test's or a helper's
/// function of the name is no node of that binding, so a tag the binding
/// holds at renders nothing, as with the semicolon.
#[test]
fn a_semicolon_free_bindings_stub_ends_with_its_line() {
    let describe = "import { describe, it, vi } from 'vitest'\nimport { render } from '@testing-library/react'\nimport type { FC } from 'react'\nimport { Card } from './Card'\ndescribe('d', () => {\n  const Card = %VALUE%\n  it('a', () => {\n    function Card() { return <b /> }\n    render(<Card />)\n  })\n  it('b', () => {\n    render(<Card />)\n  })\n})\n";
    let project = project(&[
        (
            "src/Card.tsx",
            "export function Card() { return <div>card</div> }\n",
        ),
        (
            "src/b.test.tsx",
            &describe.replace("%VALUE%", "vi.fn() as unknown as FC<{}>"),
        ),
        (
            "src/bang.test.tsx",
            &describe.replace("%VALUE%", "vi.mocked(stubs).get('Card')!"),
        ),
        (
            "src/c.test.tsx",
            "import { describe, it, vi } from 'vitest';\nimport { render } from '@testing-library/react';\nimport type { FC } from 'react';\nimport { Card } from './Card';\ndescribe('d', () => {\n  const Card = vi.fn() as unknown as FC<{}>;\n  it('a', () => {\n    function Card() { return <b />; }\n    render(<Card />);\n  });\n  it('b', () => {\n    render(<Card />);\n  });\n});\n",
        ),
        (
            "src/n.test.tsx",
            "import { it, vi } from 'vitest'\nimport { render } from '@testing-library/react'\nimport type { FC } from 'react'\nimport { Card } from './Card'\nit('n', () => {\n  const Card = vi.fn() satisfies FC<{}>\n  const helper = () => {\n    function Card() { return <b /> }\n    return <Card />\n  }\n  render(<Card />)\n})\n",
        ),
    ])
    .index();
    let graph = project.graph();
    for (file, want) in [
        ("src/b.test.tsx", vec!["9 -> src/b.test.tsx:8"]),
        ("src/bang.test.tsx", vec!["9 -> src/bang.test.tsx:8"]),
        ("src/c.test.tsx", vec!["9 -> src/c.test.tsx:8"]),
        ("src/n.test.tsx", vec![]),
    ] {
        assert_eq!(
            file_tag_links(graph, file, "Card"),
            want,
            "{file}\n{}",
            graph.report()
        );
    }
}

/// The other cases of `jsx-render-outside-function.test.ts`, each in its
/// own directory, as guards: a tag outside every function renders from the
/// value or the file the syntax tree gives it to.
#[test]
fn pr2611_a_tag_outside_every_function_renders_from_its_value_or_file() {
    let mut files: Vec<(String, String)> = Vec::new();
    let mut add = |dir: &str, extra: &[(&str, &str)]| {
        files.push((format!("{dir}/src/Card.tsx"), CARD.to_string()));
        for (path, text) in extra {
            files.push((format!("{dir}/{path}"), (*text).to_string()));
        }
    };
    add(
        "c01",
        &[(
            "src/main.tsx",
            "import { createRoot } from \"react-dom/client\";\nimport { Card } from \"./Card\";\ncreateRoot(document.getElementById(\"root\")!).render(<Card />);\n",
        )],
    );
    add(
        "c02",
        &[(
            "src/icons.tsx",
            "import { Icon } from \"./Card\";\nexport const ICONS = {\n  a: <Icon />,\n};\n",
        )],
    );
    add(
        "c03",
        &[(
            "src/Card.test.tsx",
            "import { it } from \"vitest\";\nimport { render } from \"@testing-library/react\";\nimport { Card } from \"./Card\";\nit(\"renders\", () => {\n  render(<Card />);\n});\n",
        )],
    );
    add(
        "c04",
        &[(
            "src/Table.tsx",
            "import { Cell, Card } from \"./Card\";\nexport const Row = () => <Cell />;\nexport function Table() {\n  return <Card />;\n}\nexport const ROWS = [1].map(() => <Row />);\n",
        )],
    );
    add(
        "c05",
        &[(
            "src/main.tsx",
            "import { createRoot } from \"react-dom/client\";\nimport { BrowserRouter, Routes, Route } from \"react-router-dom\";\nimport { Card, Icon } from \"./Card\";\ncreateRoot(document.getElementById(\"root\")!).render(\n  <BrowserRouter>\n    <Routes>\n      <Route path=\"/\" element={<Card />} />\n      <Route path=\"/icon\" element={<Icon />} />\n    </Routes>\n  </BrowserRouter>\n);\n",
        )],
    );
    add(
        "c06",
        &[(
            "src/Card.test.tsx",
            "import { it } from \"vitest\";\nimport { render } from \"@testing-library/react\";\nimport { Icon, Card, Cell } from \"./Card\";\nfunction wrap(Card: any) { return Card; }\nit(\"renders\", () => {\n  render(<Card />);\n});\n",
        )],
    );
    add(
        "c08",
        &[(
            "src/icons.tsx",
            "import { Icon, Cell } from \"./Card\";\nexport const a = <Icon />, b = <Cell />;\n",
        )],
    );
    add(
        "c09",
        &[(
            "src/main.tsx",
            "import { createRoot } from \"react-dom/client\";\nimport { Card } from \"./Card\";\nconst root = createRoot(document.body); root.render(<Card />);\n",
        )],
    );
    add(
        "c10",
        &[(
            "src/icons.tsx",
            "import { Icon, Cell } from \"./Card\";\nexport const ICONS = {\n  Icon: <Icon />,\n  Cell: <Cell />,\n};\n",
        )],
    );
    add(
        "c11",
        &[(
            "src/Card.test.tsx",
            "import { it, expect } from \"vitest\";\nimport { render } from \"@testing-library/react\";\nimport { Card } from \"./Card\";\nexpect(Card).toBeDefined();\nit(\"renders\", () => render(<Card />));\n",
        )],
    );
    add(
        "c12a",
        &[(
            "src/a.tsx",
            "import { Icon } from \"./Card\";\n/* note */ export const A = <Icon />;\n",
        )],
    );
    add(
        "c12b",
        &[(
            "src/a.tsx",
            "import { Icon } from \"./Card\";\nexport const A = <Icon />; /* x */\n",
        )],
    );
    add(
        "c12c",
        &[(
            "src/a.tsx",
            "import { Icon } from \"./Card\";\nexport const A = <Icon />; // the icon\r\n",
        )],
    );
    add(
        "c13",
        &[(
            "src/Panel.tsx",
            "import { Icon } from \"./Card\";\nexport class Panel {\n  static icon = <Icon />;\n}\n",
        )],
    );
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let project = project(&files).index();
    let graph = project.graph();
    let report = || graph.report();
    assert_eq!(
        renders_under(graph, "c01/"),
        ["file:main.tsx@c01/src/main.tsx -> Card@c01/src/Card.tsx"],
        "{}",
        report()
    );
    let c02 = renders_under(graph, "c02/");
    assert_eq!(c02.len(), 1, "{c02:?}\n{}", report());
    assert!(
        c02[0] == "constant:ICONS@c02/src/icons.tsx -> Icon@c02/src/Card.tsx"
            || c02[0] == "variable:ICONS@c02/src/icons.tsx -> Icon@c02/src/Card.tsx",
        "{c02:?}"
    );
    assert_eq!(
        renders_under(graph, "c03/"),
        ["file:Card.test.tsx@c03/src/Card.test.tsx -> Card@c03/src/Card.tsx"],
        "{}",
        report()
    );
    let c04 = renders_under(graph, "c04/src/Table");
    assert!(
        c04.contains(&"function:Table@c04/src/Table.tsx -> Card@c04/src/Card.tsx".to_string()),
        "{c04:?}"
    );
    assert!(c04.iter().all(|edge| !edge.starts_with("file:")), "{c04:?}");
    assert_eq!(
        c04.iter()
            .filter(|edge| edge.ends_with("-> Cell@c04/src/Card.tsx"))
            .count(),
        1,
        "{c04:?}"
    );
    assert_eq!(
        c04.iter()
            .filter(|edge| edge.ends_with("-> Card@c04/src/Card.tsx"))
            .count(),
        1,
        "{c04:?}"
    );
    assert_eq!(
        renders_under(graph, "c05/"),
        [
            "file:main.tsx@c05/src/main.tsx -> Card@c05/src/Card.tsx",
            "file:main.tsx@c05/src/main.tsx -> Icon@c05/src/Card.tsx"
        ],
        "{}",
        report()
    );
    assert_eq!(
        renders_under(graph, "c06/src/Card.test")
            .into_iter()
            .filter(|edge| edge.starts_with("file:"))
            .collect::<Vec<_>>(),
        ["file:Card.test.tsx@c06/src/Card.test.tsx -> Card@c06/src/Card.tsx"],
        "{}",
        report()
    );
    // 08: KNOWN_DIFFS "JSX render (W7-14e, OD-A4)": Rust renders from the
    // declarator the syntax tree gives each tag to, where colby gives a line
    // two values share to neither.
    let c08: Vec<String> = renders_under(graph, "c08/")
        .into_iter()
        .map(|edge| {
            edge.split_once(':')
                .map_or(edge.clone(), |(_, rest)| rest.to_string())
        })
        .collect();
    assert_eq!(
        c08,
        [
            "a@c08/src/icons.tsx -> Icon@c08/src/Card.tsx",
            "b@c08/src/icons.tsx -> Cell@c08/src/Card.tsx"
        ],
        "{}",
        report()
    );
    assert!(
        renders_under(graph, "c09/")
            .iter()
            .all(|edge| !edge.contains(":root@")),
        "{}",
        report()
    );
    let strip = |edges: Vec<String>| -> Vec<String> {
        edges
            .into_iter()
            .map(|edge| {
                edge.split_once(':')
                    .map_or(edge.clone(), |(_, rest)| rest.to_string())
            })
            .collect()
    };
    assert_eq!(
        strip(renders_under(graph, "c10/")),
        [
            "ICONS@c10/src/icons.tsx -> Cell@c10/src/Card.tsx",
            "ICONS@c10/src/icons.tsx -> Icon@c10/src/Card.tsx"
        ],
        "{}",
        report()
    );
    assert_eq!(
        renders_under(graph, "c11/"),
        ["file:Card.test.tsx@c11/src/Card.test.tsx -> Card@c11/src/Card.tsx"],
        "{}",
        report()
    );
    for dir in ["c12a", "c12b", "c12c"] {
        assert_eq!(
            strip(renders_under(graph, &format!("{dir}/src/a"))),
            [format!("A@{dir}/src/a.tsx -> Icon@{dir}/src/Card.tsx")],
            "{dir}\n{}",
            report()
        );
    }
    assert!(
        renders_under(graph, "c13/")
            .iter()
            .all(|edge| !edge.starts_with("file:")),
        "{}",
        report()
    );
}
