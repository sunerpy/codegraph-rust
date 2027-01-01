//! A React component declared through a wrapper with no render function of
//! its own (`styled.div\`…\``, `styled(Base).attrs(…)<P>\`…\``, MUI's
//! `styled(Base)(styles)`, `memo(Base)`) owns the code of its initializer,
//! minus the wrapper's own chain, and renders the component it wraps where
//! its file binds that name by a declaration or a project import (upstream
//! `react-wrapper-initializers.test.ts`, `2c4a16d0` #2738); and a `.jsx`
//! file's readers link to the file-scope values they read, as a `.js` or
//! `.tsx` file's do (`value-reference-edges.test.ts`, `3f714bcc` #2561).

use super::support::{Graph, Project, codegraph};

/// Upstream's `FILES`.
const WRAPPER_FILES: &[(&str, &str)] = &[
    (
        "package.json",
        "{\"dependencies\":{\"react\":\"^18.0.0\",\"styled-components\":\"^6.0.0\",\"react-router-dom\":\"^6.0.0\",\"antd\":\"^5.0.0\"}}",
    ),
    (
        "theme.ts",
        "export function s(key: string) { return key; }\nexport function breakpoint(size: string) { return (strings: TemplateStringsArray) => size + strings.join(''); }\nexport function labelFor(props: unknown) { return String(props); }\nexport function areEqual(a: unknown, b: unknown) { return a === b; }\nexport function pickColor(theme: unknown) { return String(theme); }\n",
    ),
    (
        "ActionButton.tsx",
        "export default function ActionButton(props: { title?: string }) {\n  return <button>{props.title}</button>;\n}\n",
    ),
    // A project namesake of react-router's Link: what styled(Link) must not
    // render.
    (
        "Link.tsx",
        "export function Link(props: { to: string }) {\n  return <a href={props.to} />;\n}\n",
    ),
    // Namesakes a guess would take for names the wrappers below don't bind
    // to them.
    (
        "other.tsx",
        "import styled from 'styled-components';\nexport const Icon = styled.i``;\nexport const Text = styled.span``;\n",
    ),
    // A base imported through a path nothing resolves (a Meteor app's
    // `/imports/…`), and one the file destructures from a library.
    (
        "unbound.tsx",
        "import styled from 'styled-components';\nimport Icon from '/imports/ui/components/icon/component';\nimport { Typography } from 'antd';\nconst { Text } = Typography;\nexport const BigIcon = styled(Icon)``;\nexport const StyledText = styled(Text)``;\n",
    ),
    (
        "ui.tsx",
        "import styled, { css } from 'styled-components';\nimport { Link } from 'react-router-dom';\nimport { memo } from 'react';\nimport ActionButton from './ActionButton';\nimport { s, breakpoint, labelFor, areEqual, pickColor } from './theme';\n\ntype Props = { active: boolean };\nconst BASE_CSS = css`color: red;`;\n\nexport const Plain = styled.div`\n  color: ${(p) => s('accent')};\n  ${BASE_CSS}\n  ${breakpoint('tablet')`padding: 0;`}\n`;\nexport const NudeButton = styled(ActionButton).attrs((props: Props) => ({ title: labelFor(props) }))<Props>`\n  width: ${(props) => s('width')};\n`;\nexport const Root = styled(ActionButton)(({ theme }) => ({ color: pickColor(theme) }));\nexport const Memoized = memo(ActionButton, areEqual);\nconst Box = styled.div``;\nexport const Card = styled(Box)``;\nexport const StyledLink = styled(Link)``;\n",
    ),
    // A styles file: TypeScript, no markup of its own.
    (
        "styles.ts",
        "import styled from 'styled-components';\nimport ActionButton from './ActionButton';\nexport const Panel = styled(ActionButton)`margin: 0;`;\n",
    ),
    // A wrapper of an element only, in a file no synthesis pass reads yet.
    (
        "bare.ts",
        "import styled from 'styled-components';\nimport ActionButton from './ActionButton';\nexport const Bare = styled.div`margin: 0;`;\n",
    ),
    (
        "Page.tsx",
        "import { NudeButton } from './ui';\nexport function Page() {\n  return <NudeButton active />;\n}\n",
    ),
];

fn wrapper_project() -> Project {
    WRAPPER_FILES
        .iter()
        .fold(Project::new(), |project, (path, text)| {
            project.file(path, text)
        })
}

/// `kind` edges out of a component, as `Source>target`, sorted, those
/// `keep` takes (upstream `edgesFrom`).
fn edges_from_components(
    graph: &Graph,
    kind: &str,
    keep: impl Fn(&super::support::EdgeRow) -> bool,
) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == kind && keep(edge))
        .filter_map(|edge| Some((graph.node(&edge.source)?, graph.node(&edge.target)?)))
        .filter(|(source, _)| source.kind == "component")
        .map(|(source, target)| format!("{}>{}", source.name, target.name))
        .collect();
    out.sort();
    out
}

fn meta_is(edge: &super::support::EdgeRow, key: &str, value: serde_json::Value) -> bool {
    edge.metadata.get(key) == Some(&value)
}

/// "attributes the calls and values in its template, attrs and style
/// function to the component".
#[test]
fn pr2738_a_wrappers_template_attrs_and_style_function_are_its_code() {
    let project = wrapper_project().index();
    let graph = project.graph();
    let calls = edges_from_components(graph, "calls", |edge| {
        edge.metadata.get("synthesizedBy").is_none()
    });
    for edge in [
        "Plain>s",
        "Plain>breakpoint",
        "NudeButton>labelFor",
        "NudeButton>s",
        "Root>pickColor",
    ] {
        assert!(
            calls.contains(&edge.to_string()),
            "{edge} in {calls:?}\n{}",
            graph.report()
        );
    }
    // The style function MUI hands the wrapper is the component's code, not
    // a function of its own named for the declarator.
    let root: Vec<&str> = graph
        .nodes
        .iter()
        .filter(|node| node.name == "Root")
        .map(|node| node.kind.as_str())
        .collect();
    assert_eq!(root, ["component"]);
    // A file-scope value the template reads, and a memo comparator passed
    // by name.
    let values = edges_from_components(graph, "references", |edge| {
        meta_is(edge, "valueRef", serde_json::json!(true))
    });
    assert!(
        values.contains(&"Plain>BASE_CSS".to_string()),
        "{values:?}\n{}",
        graph.report()
    );
    let fn_refs = edges_from_components(graph, "references", |edge| {
        meta_is(edge, "fnRef", serde_json::json!(true))
    });
    assert_eq!(fn_refs, ["Memoized>areEqual"], "{}", graph.report());
}

/// "records none of the wrapper machinery, and no function-as-value
/// reference to the wrapped component".
#[test]
fn pr2738_a_wrapper_records_no_machinery_and_no_value_of_what_it_wraps() {
    let project = wrapper_project().index();
    let graph = project.graph();
    let from_components: Vec<&str> = graph
        .unresolved
        .iter()
        .filter(|reference| {
            graph
                .node(&reference.from_node_id)
                .is_some_and(|node| node.kind == "component")
        })
        .map(|reference| reference.reference_name.as_str())
        .collect();
    for machinery in [
        "styled",
        "styled.div",
        "styled().attrs",
        "memo",
        "React.memo",
    ] {
        assert!(
            !from_components.contains(&machinery),
            "{machinery} in {from_components:?}"
        );
    }
    assert!(
        from_components
            .iter()
            .all(|name| !name.starts_with("styled(")),
        "{from_components:?}"
    );
    // The wrapped component is rendered, not passed as a value: no fn-ref
    // from the component or from the file, resolved or not.
    let mut fn_refs: Vec<String> = graph
        .unresolved
        .iter()
        .filter(|reference| reference.reference_kind == "function_ref")
        .map(|reference| reference.reference_name.clone())
        .collect();
    fn_refs.extend(
        graph
            .edges
            .iter()
            .filter(|edge| meta_is(edge, "fnRef", serde_json::json!(true)))
            .filter_map(|edge| graph.node(&edge.target))
            .map(|target| target.name.clone()),
    );
    for wrapped in ["ActionButton", "Box", "Link"] {
        assert!(
            !fn_refs.iter().any(|name| name == wrapped),
            "{wrapped} in {fn_refs:?}\n{}",
            graph.report()
        );
    }
}

/// The wrapped edges, as `Source>target@file`, sorted.
fn wrapped_edges(graph: &Graph) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| meta_is(edge, "wrapped", serde_json::json!(true)))
        .filter_map(|edge| Some((edge, graph.node(&edge.source)?, graph.node(&edge.target)?)))
        .map(|(edge, source, target)| {
            assert_eq!(edge.kind, "calls");
            assert_eq!(
                edge.metadata.get("synthesizedBy"),
                Some(&serde_json::json!("jsx-render"))
            );
            assert_eq!(
                edge.metadata.get("via"),
                Some(&serde_json::json!(target.name))
            );
            format!("{}>{}@{}", source.name, target.name, target.file_path)
        })
        .collect();
    out.sort();
    out
}

/// "renders the component it wraps, bound as a tag of that name in its
/// file".
#[test]
fn pr2738_a_wrapper_renders_the_component_its_file_binds() {
    let project = wrapper_project().index();
    let graph = project.graph();
    assert_eq!(
        wrapped_edges(graph),
        [
            "Card>Box@ui.tsx",
            "Memoized>ActionButton@ActionButton.tsx",
            "NudeButton>ActionButton@ActionButton.tsx",
            "Panel>ActionButton@ActionButton.tsx",
            "Root>ActionButton@ActionButton.tsx",
        ],
        "{}",
        graph.report()
    );
    // react-router's Link renders no project namesake, nor does a name the
    // file imports from a module the index can't follow, or destructures
    // itself.
    for wrapper in ["StyledLink", "BigIcon", "StyledText"] {
        let out = edges_from_components(graph, "calls", |_| true);
        assert!(
            out.iter()
                .all(|edge| !edge.starts_with(&format!("{wrapper}>"))),
            "{wrapper}: {out:?}"
        );
    }
}

/// "lets explore follow a render flow through the wrapper to the component
/// it wraps".
#[test]
fn pr2738_explore_follows_a_render_flow_through_the_wrapper() {
    let project = wrapper_project().index();
    let output = codegraph(
        project.root(),
        ["explore", "Page NudeButton ActionButton", "-p", "."],
    );
    let text = String::from_utf8(output.stdout).expect("explore prints UTF-8");
    let at = text
        .find("**Flow")
        .unwrap_or_else(|| panic!("no Flow:\n{text}"));
    let steps: Vec<String> = text[at..]
        .lines()
        .filter_map(|line| {
            let (number, rest) = line.split_once(". ")?;
            number.parse::<u32>().ok()?;
            Some(format!("{number}. {}", rest.split(' ').next()?))
        })
        .take(3)
        .collect();
    assert_eq!(
        steps,
        ["1. Page", "2. NudeButton", "3. ActionButton"],
        "{text}"
    );
}

/// "draws the render link when a sync turns a wrapper in a file with no
/// markup onto a component".
#[test]
fn pr2738_a_sync_draws_the_render_link_of_a_styles_file() {
    let mut project = wrapper_project().index();
    let wrapped = |graph: &Graph| -> Vec<String> {
        wrapped_edges(graph)
            .into_iter()
            .filter(|edge| edge.starts_with("Bare>"))
            .collect()
    };
    assert_eq!(wrapped(project.graph()), Vec::<String>::new());
    // No markup, no synthesized edge and the same component names before
    // and after: only the wrapper itself says the JSX edges need redrawing.
    project.write(
        "bare.ts",
        "import styled from 'styled-components';\nimport ActionButton from './ActionButton';\nexport const Bare = styled(ActionButton)`margin: 0;`;\n",
    );
    let graph = project.sync();
    assert_eq!(
        wrapped(graph),
        ["Bare>ActionButton@ActionButton.tsx"],
        "{}",
        graph.report()
    );
}

/// A wrapper written at the file's top binds the name it wraps as the top
/// does: a function's local of that name is no declaration of the file's,
/// so the file's import decides, and with none the wrapper renders nothing.
#[test]
fn a_wrapper_renders_no_functions_local_of_the_name_it_wraps() {
    let project = Project::new()
        .file(
            "package.json",
            "{\"dependencies\":{\"react\":\"^18.0.0\",\"styled-components\":\"^6.0.0\"}}",
        )
        .file(
            "src/Inner.tsx",
            "export function Inner() { return <i />; }\n",
        )
        .file(
            "src/Nested.tsx",
            "import styled from 'styled-components';\nimport { Inner } from './Inner';\nfunction Toolbar() {\n  const Inner = () => <b />;\n  return <Inner />;\n}\nexport const Fancy = styled(Inner)`x`;\n",
        )
        .file(
            "src/Local.tsx",
            "import styled from 'styled-components';\nfunction Shell() {\n  function Frame() { return <b />; }\n  return <Frame />;\n}\nexport const Framed = styled(Frame)`x`;\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        wrapped_edges(graph),
        ["Fancy>Inner@src/Inner.tsx"],
        "{}",
        graph.report()
    );
}

/// A top-level object's property function of the name a wrapper wraps is
/// that object's, not the file's declaration of the name: the wrapper
/// renders the import.
#[test]
fn a_wrapper_renders_no_object_propertys_function_of_the_name_it_wraps() {
    let project = Project::new()
        .file(
            "package.json",
            "{\"dependencies\":{\"react\":\"^18.0.0\",\"styled-components\":\"^6.0.0\"}}",
        )
        .file(
            "src/Inner.tsx",
            "export function Inner() { return <i />; }\n",
        )
        .file(
            "src/Parts.tsx",
            "import styled from 'styled-components';\nimport { Inner } from './Inner';\nconst parts = { Inner: () => <b />, Other() { return <i />; } };\nexport const Fancy = styled(Inner)`color: red;`;\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        wrapped_edges(graph),
        ["Fancy>Inner@src/Inner.tsx"],
        "{}",
        graph.report()
    );
}

/// A declaration inside any bracket of the file is no top-level declaration
/// of it, though no node holds it: a TS namespace's member, a function in
/// an `if` block, a constant in a bare block. A wrapper of that name renders
/// the import. A declarator list's second declarator, a top-level call's
/// callback and a class's static members read as before, and so does a
/// file whose brackets the literal blanker loses (a self-closing tag read
/// as a regular expression, an apostrophe that hides a `)`): its top-level
/// declarations are the ones no node holds.
#[test]
fn a_wrapper_renders_no_blocks_declaration_of_the_name_it_wraps() {
    let project = Project::new()
        .file(
            "package.json",
            "{\"dependencies\":{\"react\":\"^18.0.0\",\"styled-components\":\"^6.0.0\"}}",
        )
        .file(
            "src/Inner.tsx",
            "export function Inner() { return <b />; }\nexport function Pill() { return <b />; }\nexport function Leaf() { return <b />; }\nexport function Mono() { return <b />; }\nexport function Icon() { return <i />; }\n",
        )
        .file(
            "src/Ns.tsx",
            "import styled from 'styled-components';\nimport { Pill } from './Inner';\nexport namespace UI {\n  export const Pill = () => <i />;\n}\nexport const Pilled = styled(Pill)`x: y;`;\n",
        )
        .file(
            "src/Blk.tsx",
            "import styled from 'styled-components';\nimport { Leaf } from './Inner';\nif (import.meta.env.DEV) {\n  function Leaf() { return <i />; }\n  console.log(Leaf);\n}\nexport const Leafed = styled(Leaf)`x: y;`;\n",
        )
        .file(
            "src/Lbl.tsx",
            "import styled from 'styled-components';\nimport { Mono } from './Inner';\n{\n  const Mono = () => <i />;\n  console.log(Mono);\n}\nexport const Monoed = styled(Mono)`x: y;`;\n",
        )
        .file(
            "src/List.tsx",
            "import styled from 'styled-components';\nimport { Inner } from './Inner';\nexport const size = 1, Inner2 = () => <i />;\nexport const Listed = styled(Inner2)`x: y;`;\n",
        )
        .file(
            "src/Cb.tsx",
            "import styled from 'styled-components';\nimport { Mono } from './Inner';\nexport const registry = register(() => { function Mono() { return <i />; } return Mono; });\nexport const Called = styled(Mono)`x: y;`;\n",
        )
        .file(
            "src/Cls.tsx",
            "import styled from 'styled-components';\nimport { Inner } from './Inner';\nexport class Holder { static Inner = () => <i />; static { const Pill = () => <i />; } }\nexport const Classed = styled(Inner)`x: y;`;\n",
        )
        .file(
            "src/Shift.tsx",
            "import { memo } from 'react';\nimport { Icon } from './Inner';\nexport function A({ on }) {\n  return <div>{on && <Icon size={2} />}</div>;\n}\nfunction Row() { return <li />; }\nexport const Shifted = memo(Row);\nexport function B({ on }) {\n  return <p><Icon size={1} /> {on && <em>*</em>}</p>;\n}\n",
        )
        .file(
            "src/Paren.tsx",
            "import { memo } from 'react';\nexport function Note() {\n  return <p>(Don't)</p>;\n}\nfunction Row() { return <li />; }\nexport const Parened = memo(Row);\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        wrapped_edges(graph),
        [
            "Called>Mono@src/Inner.tsx",
            "Classed>Inner@src/Inner.tsx",
            "Leafed>Leaf@src/Inner.tsx",
            "Listed>Inner2@src/List.tsx",
            "Monoed>Mono@src/Inner.tsx",
            "Parened>Row@src/Paren.tsx",
            "Pilled>Pill@src/Inner.tsx",
            "Shifted>Row@src/Shift.tsx",
        ],
        "{}",
        graph.report()
    );
}

/// An apostrophe in JSX text hides a `(` and a later line's text holds the
/// `)`, which closes nothing: the file's brackets do not pair as its blanked
/// code reads them, so the node reading alone decides, and the stray `)`
/// does not stretch an earlier bracket group over a component declared
/// before it. The wrapper renders the file's own top-level declaration.
#[test]
fn a_wrapper_renders_its_files_declaration_where_its_brackets_do_not_pair() {
    let project = Project::new()
        .file(
            "package.json",
            "{\"dependencies\":{\"react\":\"^18.0.0\",\"styled-components\":\"^6.0.0\"}}",
        )
        .file(
            "src/Tpl.tsx",
            "import styled from 'styled-components';\nimport { memo } from 'react';\nexport const A = () => <p>Don't (</p>;\nconst Row = styled.li`x: y;`;\nexport const B = <p>see)</p>;\nexport const Rowed = memo(Row);\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        wrapped_edges(graph),
        ["Rowed>Row@src/Tpl.tsx"],
        "{}",
        graph.report()
    );
}

/// A wrapper's link and a default export: a default import's tag of a
/// default-exported wrapper renders the component the wrapper hands over,
/// as React's resolver already reads it (`handed_component`, unchanged),
/// and the wrapper renders what it wraps; a default export written as the
/// wrapper call itself declares no component, and its file keeps the
/// function value it passes (as upstream). A lower-case memoized helper
/// stays a constant (`const cache = memo(compute)`), its value read by the
/// declaration as before.
#[test]
fn a_default_exported_wrapper_renders_what_it_wraps() {
    let project = Project::new()
        .file("package.json", "{\"dependencies\":{\"react\":\"^18.0.0\"}}")
        .file(
            "src/Wrapped.tsx",
            "import { memo } from 'react';\nfunction Inner() {\n  return <i />;\n}\nconst Wrapped = memo(Inner);\nexport default Wrapped;\n",
        )
        .file(
            "src/Bare.tsx",
            "import { memo } from 'react';\nfunction Core() {\n  return <b />;\n}\nexport default memo(Core);\n",
        )
        .file(
            "src/cache.ts",
            "import { memo } from 'react';\nexport function compute() { return 1; }\nexport const cache = memo(compute);\n",
        )
        .file(
            "src/Use.tsx",
            "import W from './Wrapped';\nexport function Use() {\n  return <W />;\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        wrapped_edges(graph),
        ["Wrapped>Inner@src/Wrapped.tsx"],
        "{}",
        graph.report()
    );
    graph.assert_edge(
        "function Use",
        "references",
        "function Inner",
        Some("framework"),
    );
    graph.assert_no_edge("file:src/Wrapped.tsx", "references", "function Inner");
    // `export default memo(Core)`: no declarator, no component.
    assert!(graph.nodes_named("component", "Core").is_empty());
    assert!(
        graph
            .edges_matching("file:src/Bare.tsx", "references", "function Core")
            .iter()
            .any(|edge| meta_is(edge, "fnRef", serde_json::json!(true))),
        "{}",
        graph.report()
    );
    assert_eq!(graph.nodes_named("constant", "cache").len(), 1);
    graph.assert_edge("constant cache", "references", "function compute", None);
    assert!(graph.nodes_named("component", "cache").is_empty());
}

/// "edges readers in a .jsx file, as it does the same code in .js or .tsx"
/// (`3f714bcc`), with the plan's `c55efeef` probe (`b19-jsx-value-refs`).
#[test]
fn pr2561_a_jsx_files_readers_link_to_the_values_they_read() {
    let project = Project::new()
        .file("package.json", "{\"dependencies\":{\"react\":\"^18.0.0\"}}")
        .file(
            "routes.jsx",
            "import { lazy } from 'react';\nimport Loadable from './Loadable';\nconst LoginPage = Loadable(lazy(() => import('./pages/Login')));\nconst NAV_ITEMS = [{ path: '/login', label: 'Login' }];\nexport function AuthRoutes() {\n  return <LoginPage />;\n}\nexport function Nav() {\n  return <ul>{NAV_ITEMS.map((item) => <li key={item.path}>{item.label}</li>)}</ul>;\n}",
        )
        .file(
            "src/App.jsx",
            "const LoginPage = { path: '/login' }\nexport function App() { return LoginPage.path }\n",
        )
        .file(
            "src/App2.tsx",
            "const LoginPage2 = { path: '/login' }\nexport function App2() { return LoginPage2.path }\n",
        )
        .index();
    let graph = project.graph();
    let readers = |target: &str| -> Vec<String> {
        let mut out: Vec<String> = graph
            .edges
            .iter()
            .filter(|edge| meta_is(edge, "valueRef", serde_json::json!(true)))
            .filter_map(|edge| Some((graph.node(&edge.source)?, graph.node(&edge.target)?)))
            .filter(|(_, to)| to.name == target)
            .map(|(from, _)| from.name.clone())
            .collect();
        out.sort();
        out
    };
    assert_eq!(
        readers("LoginPage"),
        ["App", "AuthRoutes"],
        "{}",
        graph.report()
    );
    assert_eq!(readers("NAV_ITEMS"), ["Nav"], "{}", graph.report());
    assert_eq!(readers("LoginPage2"), ["App2"], "{}", graph.report());
}
