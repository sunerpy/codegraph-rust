//! The TypeScript and JavaScript type hierarchy: an interface's `extends`
//! (upstream `ts-interface-extends.test.ts`, `e97012eb` #2726), a JavaScript
//! class's `extends`, a TypeScript class's `implements Store<string>`
//! (`generic-supertypes.test.ts`, `8f8f04b7`), an abstract method
//! (`ts-abstract-methods.test.ts`, `c7b50382` #2653) and a class head whose
//! type parameters constrain (`ts-generic-class-heads.test.ts`, `d3a778d0`
//! #2648). Each upstream file is one fixture project here; upstream's
//! kernel-and-wasm parity cases have no Rust subject (one engine).

use super::support::{Graph, Indexed, NodeRow, Project, assert_edge, assert_no_edge, codegraph};

const APP: &str = "{\"name\":\"app\"}\n";

/// The one node of `file` named `name` that is no file or import node.
#[track_caller]
fn node_in<'g>(graph: &'g Graph, file: &str, name: &str) -> &'g NodeRow {
    let found: Vec<&NodeRow> = graph
        .nodes
        .iter()
        .filter(|node| {
            node.file_path == file
                && node.name == name
                && !matches!(node.kind.as_str(), "file" | "import")
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "{file} {name}: {found:?}\n{}",
        graph.report()
    );
    found[0]
}

/// `<kind> <file>:<qualified name>` of the supertype edges `name` in `file`
/// declares, sorted (upstream `supertypes`).
fn supertypes(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let node = node_in(graph, file, name);
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| {
            edge.source == node.id && matches!(edge.kind.as_str(), "extends" | "implements")
        })
        .filter_map(|edge| {
            let target = graph.node(&edge.target)?;
            Some(format!(
                "{} {}:{}",
                edge.kind, target.file_path, target.qualified_name
            ))
        })
        .collect();
    out.sort();
    out
}

/// `<file>:<qualified name>` of every call the function `name` in `file`
/// makes, sorted (upstream `callees`).
fn callees(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let node = node_in(graph, file, name);
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.source == node.id && edge.kind == "calls")
        .filter_map(|edge| {
            let target = graph.node(&edge.target)?;
            Some(format!("{}:{}", target.file_path, target.qualified_name))
        })
        .collect();
    out.sort();
    out
}

/// `<base> -> <override>` for every override-dispatch edge (`synthesizedBy:
/// interface-impl`) out of `file`'s nodes, by qualified name, sorted.
fn overrides(graph: &Graph, file: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| {
            edge.kind == "calls"
                && edge.metadata.get("synthesizedBy").and_then(|v| v.as_str())
                    == Some("interface-impl")
        })
        .filter_map(|edge| {
            let source = graph.node(&edge.source)?;
            let target = graph.node(&edge.target)?;
            (source.file_path == file)
                .then(|| format!("{} -> {}", source.qualified_name, target.qualified_name))
        })
        .collect();
    out.sort();
    out
}

/// The type hierarchy of `node` (`build_type_hierarchy`, the port of
/// upstream `buildTypeHierarchy`), read through the project's index.
#[track_caller]
fn hierarchy(project: &Indexed, node: &NodeRow) -> codegraph_graph::hierarchy::TypeHierarchy {
    let paths = codegraph_core::IndexPaths::resolve(project.root(), None).unwrap();
    let store = codegraph_store::Store::open_for_read(
        &paths,
        std::time::Instant::now() + std::time::Duration::from_secs(30),
        || false,
    )
    .expect("read the index");
    let focus = store.node_by_id(&node.id).unwrap().expect("the node");
    codegraph_graph::hierarchy::build_type_hierarchy(&store, &focus).expect("a hierarchy")
}

/// `<depth> <relation> <name>` of each hierarchy entry, in order.
fn hierarchy_lines(entries: &[codegraph_graph::hierarchy::HierarchyEntry]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| {
            format!(
                "{} {} {}",
                entry.depth,
                entry.relation.as_str(),
                entry.node.name
            )
        })
        .collect()
}

/// The interfaces and classes `codegraph impact` reaches from `name` in
/// `file`, by name, sorted (upstream `getImpactRadius`).
fn impact_types(project: &Indexed, file: &str, name: &str) -> Vec<String> {
    let graph = project.graph();
    let output = codegraph(
        project.root(),
        [
            "impact", name, "-p", ".", "--depth", "3", "--file", file, "--json",
        ],
    );
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("impact --json output");
    let mut out: Vec<String> = value["definitions"]
        .as_array()
        .expect("impact definitions")
        .iter()
        .flat_map(|d| d["affected"].as_array().expect("affected").iter())
        .filter_map(|a| graph.node(a["id"].as_str()?))
        .filter(|n| matches!(n.kind.as_str(), "interface" | "class"))
        .map(|n| n.name.clone())
        .collect();
    out.push(name.to_string());
    out.sort();
    out.dedup();
    out
}

const MODEL: &str = "import { Shape, Named } from './shapes';
import * as shapes from './shapes';
import { Repo } from './repo';
import { ButtonProps } from '@mui/material';
import { Options } from 'lib';

interface Base {
  a(): void;
}
interface Other {
  b(): void;
}
export interface Sub extends Base {}
export interface Both extends Base, Other {}
export interface Circle extends Shape, Named {}
export interface Square extends shapes.Shape {}
export interface User { id: string }
export interface UserRepo extends Repo<User> {}
export interface MyButtonProps extends ButtonProps {}
export interface MyOptions extends Options {}
export interface MyError extends Error {}
export interface Picked extends Omit<Base, 'a'> {}
export interface Callable extends Function {}
export interface Located extends GlobalShape {}
export interface WindowWithApp extends Window {}
class BaseImpl {}
export class Impl extends BaseImpl implements Sub {
  a(): void {}
}
";

/// Upstream's "an interface links the interfaces it extends" tree.
fn interface_extends_project() -> Indexed {
    Project::new()
        .file(
            "package.json",
            "{\"name\":\"app\",\"dependencies\":{\"@mui/material\":\"^5.0.0\",\"lib\":\"^1.0.0\"}}\n",
        )
        .file(
            "src/shapes.ts",
            "export interface Shape {\n  area(): number;\n}\nexport interface Named {\n  name: string;\n}\n",
        )
        .file("src/repo.ts", "export interface Repo<T> {\n  find(id: string): T;\n}\n")
        // Namesakes of the package's ButtonProps and of the global Error.
        .file(
            "src/legacy/button.ts",
            "export interface ButtonProps {\n  legacy: true;\n}\nexport class Error {}\n",
        )
        // The repository declares the package 'lib' itself (#2718).
        .file(
            "typings/lib.d.ts",
            "declare module 'lib' {\n  export interface Options { verbose: boolean }\n}\n",
        )
        // A module's own `Omit`, a namespace's `Function`, and two globals: a
        // script's top level and a module's `declare global`.
        .file(
            "src/legacy/quick.ts",
            "export type Omit<T, K extends keyof T> = Pick<T, Exclude<keyof T, K>>;\n",
        )
        .file(
            "typings/fig.d.ts",
            "declare namespace Fig {\n  type Function<T = void, R = void> = (param: T) => R;\n}\n",
        )
        .file("typings/globals.d.ts", "interface GlobalShape {\n  id: string;\n}\n")
        .file(
            "src/globals.ts",
            "export const appName = 'app';\ndeclare global {\n  interface Window {\n    appName: string;\n  }\n}\n",
        )
        .file("src/model.ts", MODEL)
        .index()
}

/// Upstream `ts-interface-extends.test.ts`, "an interface links the
/// interfaces it extends": a same-file, imported (named and namespace),
/// parameterized and repository-declared supertype each links; a package's
/// type, a global and a name the module neither imports nor declares, nor
/// finds in the global scope, link nothing; a class's clauses are as
/// before; and the type hierarchy and the impact of a change run through
/// the interface.
#[test]
fn an_interface_links_the_interfaces_it_extends() {
    let project = interface_extends_project();
    let graph = project.graph();
    let report = graph.report();
    let model = "src/model.ts";

    // A same-file supertype, and several.
    assert_eq!(
        supertypes(graph, model, "Sub"),
        ["extends src/model.ts:Base"],
        "{report}"
    );
    assert_eq!(
        supertypes(graph, model, "Both"),
        ["extends src/model.ts:Base", "extends src/model.ts:Other"],
        "{report}"
    );
    // An imported supertype, through a named import and a namespace import.
    assert_eq!(
        supertypes(graph, model, "Circle"),
        ["extends src/shapes.ts:Named", "extends src/shapes.ts:Shape"],
        "{report}"
    );
    assert_eq!(
        supertypes(graph, model, "Square"),
        ["extends src/shapes.ts:Shape"],
        "{report}"
    );
    // A parameterized supertype, by its name.
    assert_eq!(
        supertypes(graph, model, "UserRepo"),
        ["extends src/repo.ts:Repo"],
        "{report}"
    );
    // A package's type or a global never reaches a project namesake.
    assert_eq!(
        supertypes(graph, model, "MyButtonProps"),
        Vec::<String>::new(),
        "{report}"
    );
    assert_eq!(
        supertypes(graph, model, "MyError"),
        Vec::<String>::new(),
        "{report}"
    );
    // A name the module doesn't import is its own or a global, never another
    // module's or a namespace's.
    assert_eq!(
        supertypes(graph, model, "Picked"),
        Vec::<String>::new(),
        "{report}"
    );
    assert_eq!(
        supertypes(graph, model, "Callable"),
        Vec::<String>::new(),
        "{report}"
    );
    assert_eq!(
        supertypes(graph, model, "Located"),
        ["extends typings/globals.d.ts:GlobalShape"],
        "{report}"
    );
    assert_eq!(
        supertypes(graph, model, "WindowWithApp"),
        ["extends src/globals.ts:Window"],
        "{report}"
    );
    // A class's extends and implements are unchanged.
    assert_eq!(
        supertypes(graph, model, "Impl"),
        [
            "extends src/model.ts:BaseImpl",
            "implements src/model.ts:Sub"
        ],
        "{report}"
    );

    // The type hierarchy runs through the interface: above a class
    // implementing it, and below its supertype.
    let above = hierarchy(&project, node_in(graph, model, "Impl"));
    assert_eq!(
        hierarchy_lines(&above.ancestors),
        ["1 extends BaseImpl", "1 implements Sub", "2 extends Base"],
        "{report}"
    );
    let below = hierarchy(&project, node_in(graph, model, "Base"));
    let mut descendants = hierarchy_lines(&below.descendants);
    descendants.sort();
    assert_eq!(
        descendants,
        ["1 extends Both", "1 extends Sub", "2 implements Impl"],
        "{report}"
    );

    // A change to an interface reaches the interfaces built on it, and their
    // implementers.
    assert_eq!(
        impact_types(&project, model, "Base"),
        ["Base", "Both", "Impl", "Sub"],
        "{report}"
    );
}

/// The same tree's interface over a package's type the repository declares
/// itself (`declare module 'lib'`, upstream #2718), which links to that
/// declaration.
#[test]
#[ignore = "B-JS4: an import of a package the repository declares with `declare module` binds that declaration"]
fn an_interface_extends_the_repositorys_own_declaration_of_a_packages_type() {
    let project = interface_extends_project();
    let graph = project.graph();
    assert_eq!(
        supertypes(graph, "src/model.ts", "MyOptions"),
        ["extends typings/lib.d.ts:Options"],
        "{}",
        graph.report()
    );
}

/// Upstream's "a call through an interface reaches the method its
/// supertype declares" tree.
fn interface_calls_project() -> Indexed {
    Project::new()
        .file("package.json", APP)
        .file(
            "src/types.ts",
            "export interface HomeAssistantRegistries { entities: string[] }
export interface HomeAssistantInternationalization { language: string }
export interface HomeAssistantApi {
  callService(domain: string): void;
}
export interface HomeAssistantFormatters {
  formatEntityName(entity: string): string;
}
export interface HomeAssistantConnection { connected: boolean }
export interface HomeAssistantUI { themes: string[] }
export interface HomeAssistantConfig { config: string }
export interface HomeAssistant
  extends
    HomeAssistantRegistries,
    HomeAssistantInternationalization,
    HomeAssistantApi,
    HomeAssistantFormatters,
    HomeAssistantConnection,
    HomeAssistantUI,
    HomeAssistantConfig {
  user: string;
}
",
        )
        // A namesake method in an unrelated file.
        .file(
            "src/resources/completions.ts",
            "export interface HassArgHoverContext {\n  formatEntityName(entity: string): string;\n}\n",
        )
        .file(
            "src/data/describe.ts",
            "import type { HomeAssistant } from '../types';
export function describe(hass: HomeAssistant): string {
  hass.callService('light');
  return hass.formatEntityName('light.kitchen');
}
",
        )
        // Another app's IDisposable, ahead of the project's own in the index.
        .file(
            "extensions/copilot/src/util/lifecycle.ts",
            "export interface IDisposable {\n  dispose(): void;\n}\n",
        )
        .file("src/base/lifecycle.ts", "export interface IDisposable {\n  dispose(): void;\n}\n")
        .file(
            "src/otel/receiver.ts",
            "import { IDisposable } from '../base/lifecycle';
export interface ILocalReceiver extends IDisposable {
  readonly port: number;
}
export async function startReceiver(port: number): Promise<ILocalReceiver> {
  return { port, dispose() {} };
}
",
        )
        .file(
            "src/otel/run.ts",
            "import { startReceiver } from './receiver';
export async function run(): Promise<void> {
  const receiver = await startReceiver(0);
  receiver.dispose();
}
",
        )
        // A project interface named like Node's `NodeJS.ReadableStream`.
        .file(
            "src/base/stream.ts",
            "export interface ReadableStreamEvents<T> {
  on(event: 'data', listener: (data: T) => void): void;
}
export interface ReadableStream<T> extends ReadableStreamEvents<T> {
  pause(): void;
}
",
        )
        .file(
            "src/shim/runner.ts",
            "export function listen(stream: NodeJS.ReadableStream, listener: (chunk: string) => void): void {
  stream.on('data', listener);
}
",
        )
        // Two supertypes that both have the method, one through its own
        // supertype, again over a head too long to read.
        .file(
            "src/widgets.ts",
            "export interface IBase {
  render(): void;
}
export interface IMiddle extends IBase {}
export interface IRenderable {
  render(): void;
}
export interface ISized { width: number }
export interface IPositioned { x: number }
export interface IStyled { color: string }
export interface INamed { name: string }
export interface IVisible { visible: boolean }
export interface IWidget
  extends
    IMiddle,
    ISized,
    IPositioned,
    IStyled,
    INamed,
    IVisible,
    IRenderable {}
export function draw(widget: IWidget): void {
  widget.render();
}
",
        )
        .index()
}

/// Upstream `ts-interface-extends.test.ts`, "a call through an interface
/// reaches the method its supertype declares": a type from outside the
/// project reaches none of a project namesake's supertypes; and the
/// supertypes are searched each and then its own supertypes, in the order
/// they are written. KEEP-RUST: upstream's "the supertype the interface
/// extends, not a same-named one elsewhere", `receiver.dispose()` on the
/// value awaited from `startReceiver` (`Promise<ILocalReceiver>`,
/// `ILocalReceiver extends IDisposable`), reaches the imported
/// `IDisposable::dispose` there; here an awaited value takes only a method
/// its type declares and walks no supertype, because the awaited
/// function's module names that type and a sync of the call's file does
/// not read it again, so the call links `startReceiver` alone. The
/// imported `IDisposable` over another app's is pinned through a typed
/// parameter by
/// `a_call_through_an_interface_takes_the_imported_supertype_in_either_folder_order`.
#[test]
fn a_call_through_an_interface_reaches_the_method_its_supertype_declares() {
    let project = interface_calls_project();
    let graph = project.graph();
    let report = graph.report();

    assert_eq!(
        callees(graph, "src/otel/run.ts", "run"),
        ["src/otel/receiver.ts:startReceiver"],
        "{report}"
    );
    assert_eq!(
        callees(graph, "src/shim/runner.ts", "listen"),
        Vec::<String>::new(),
        "{report}"
    );
    assert_eq!(
        callees(graph, "src/widgets.ts", "draw"),
        ["src/widgets.ts:IBase::render"],
        "{report}"
    );
}

/// The same tree's call through a parameter typed by an imported composite
/// interface: the member of the supertype that declares it, not a
/// namesake's.
#[test]
#[ignore = "B-TS3: a typed parameter's type is looked up in the file it is imported from"]
fn a_call_through_an_imported_interface_reaches_the_method_its_supertype_declares() {
    let project = interface_calls_project();
    let graph = project.graph();
    assert_eq!(
        callees(graph, "src/data/describe.ts", "describe"),
        [
            "src/types.ts:HomeAssistantApi::callService",
            "src/types.ts:HomeAssistantFormatters::formatEntityName",
        ],
        "{}",
        graph.report()
    );
}

/// The walk through an interface's own supertypes does not depend on the
/// order the index lists two same-named interfaces in: the importing
/// file's one is taken with its folder sorting first or last.
#[test]
fn a_call_through_an_interface_takes_the_imported_supertype_in_either_folder_order() {
    for (mine, theirs) in [("a", "z"), ("z", "a")] {
        let project = Project::new()
            .file("package.json", APP)
            .file(
                &format!("{theirs}/lifecycle.ts"),
                "export interface IDisposable {\n  dispose(): void;\n}\n",
            )
            .file(
                &format!("{mine}/lifecycle.ts"),
                "export interface IDisposable {\n  dispose(): void;\n}\n",
            )
            .file(
                &format!("{mine}/receiver.ts"),
                "import { IDisposable } from './lifecycle';\nexport interface IReceiver extends IDisposable {\n  readonly port: number;\n}\nexport function stop(receiver: IReceiver): void {\n  receiver.dispose();\n}\n",
            )
            .index();
        let graph = project.graph();
        assert_eq!(
            callees(graph, &format!("{mine}/receiver.ts"), "stop"),
            [format!("{mine}/lifecycle.ts:IDisposable::dispose")],
            "{mine}/{theirs}\n{}",
            graph.report()
        );
        assert_eq!(
            supertypes(graph, &format!("{mine}/receiver.ts"), "IReceiver"),
            [format!("extends {mine}/lifecycle.ts:IDisposable")],
            "{mine}/{theirs}\n{}",
            graph.report()
        );
    }
}

/// The walk by a type's name follows classes' supertypes only: a value
/// typed by the interface its file imports reaches none of the supertypes
/// a same-named interface elsewhere extends (upstream #2726's
/// `esClassSupertypes`).
#[test]
fn a_call_through_an_interface_reaches_no_namesakes_supertype() {
    let project = Project::new()
        .file("package.json", APP)
        .file(
            "src/a/stream.ts",
            "export interface Events {\n  on(event: string): void;\n}\nexport interface Stream extends Events {\n  pause(): void;\n}\n",
        )
        .file("src/b/stream.ts", "export interface Stream {\n  pause(): void;\n}\n")
        .file(
            "src/b/run.ts",
            "import { Stream } from './stream';\nexport function listen(s: Stream): void {\n  s.on('data');\n}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert_edge!(graph, "interface Stream @src/a/stream.ts" => extends => "interface Events");
    assert_eq!(
        callees(graph, "src/b/run.ts", "listen"),
        Vec::<String>::new(),
        "{report}"
    );
}

/// Two JavaScript modules each declare a class `Widget` over a different
/// base: the walk by a type's name takes the one the call's file imports,
/// or the file's own `Widget` (one with no base, and one an imported class
/// extends), never the union of every `Widget`'s bases.
#[test]
fn a_javascript_call_walks_only_the_namesake_class_its_file_can_see() {
    let project = Project::new()
        .file("package.json", APP)
        .file("src/zeta.js", "export class Zeta {\n  render() {\n    return 1;\n  }\n}\n")
        .file("src/alpha.js", "export class Alpha {\n  render() {\n    return 2;\n  }\n}\n")
        .file(
            "src/a.js",
            "import { Zeta } from './zeta';\nexport class Widget extends Zeta {}\n",
        )
        .file(
            "src/b.js",
            "import { Alpha } from './alpha';\nexport class Widget extends Alpha {}\n",
        )
        .file(
            "src/c.js",
            "import { Widget } from './a';\nexport function go() {\n  const w = new Widget();\n  w.render();\n}\n",
        )
        .file(
            "src/d.js",
            "class Widget {}\nexport function lone() {\n  const w = new Widget();\n  w.render();\n}\n",
        )
        .file(
            "src/e.js",
            "import { Zeta } from './zeta';\nimport { Gadget } from './g';\nexport class Widget extends Zeta {}\nexport function own() {\n  const g = new Gadget();\n  g.render();\n}\n",
        )
        .file(
            "src/g.js",
            "import { Widget } from './e';\nexport class Gadget extends Widget {}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        callees(graph, "src/c.js", "go"),
        ["src/zeta.js:Zeta::render"],
        "{report}"
    );
    assert_eq!(
        callees(graph, "src/d.js", "lone"),
        Vec::<String>::new(),
        "{report}"
    );
    assert_eq!(
        callees(graph, "src/e.js", "own"),
        ["src/zeta.js:Zeta::render"],
        "{report}"
    );
}

/// Past the first class, a JavaScript walk climbs each class's own
/// `extends` edge, whichever `Widget` the call's file can see: an imported
/// `Gadget` extends the `Widget` its own module imports, so its method is
/// that `Widget`'s base's, when the call's file sees no `Widget` at all and
/// when it declares a `Widget` of its own over another base. A `Widget`
/// with no base ends the walk, whatever base another module's `Widget` has.
#[test]
fn a_javascript_walk_past_the_first_class_climbs_each_class_s_own_base() {
    const GADGET: &str = "import { Widget } from './a';\nexport class Gadget extends Widget {}\n";
    let seen_nowhere = Project::new()
        .file("package.json", APP)
        .file("src/zeta.js", "export class Zeta {\n  render() {\n    return 1;\n  }\n}\n")
        .file("src/alpha.js", "export class Alpha {\n  draw() {\n    return 2;\n  }\n}\n")
        .file(
            "src/a.js",
            "import { Zeta } from './zeta';\nexport class Widget extends Zeta {}\n",
        )
        .file(
            "src/b.js",
            "import { Alpha } from './alpha';\nexport class Widget extends Alpha {}\n",
        )
        .file("src/g.js", GADGET)
        .file(
            "src/c.js",
            "import { Gadget } from './g';\nexport function go() {\n  const x = new Gadget();\n  x.render();\n}\n",
        )
        .index();
    let own_namesake = Project::new()
        .file("package.json", APP)
        .file("src/alpha.js", "export class Alpha {\n  render() {\n    return 1;\n  }\n}\n")
        .file("src/zeta.js", "export class Zeta {\n  render() {\n    return 2;\n  }\n}\n")
        .file(
            "src/a.js",
            "import { Alpha } from './alpha';\nexport class Widget extends Alpha {}\n",
        )
        .file("src/g.js", GADGET)
        .file(
            "src/c.js",
            "import { Zeta } from './zeta';\nimport { Gadget } from './g';\nclass Widget extends Zeta {}\nexport function go() {\n  const x = new Gadget();\n  x.render();\n}\nexport { Widget };\n",
        )
        .index();
    let baseless = Project::new()
        .file("package.json", APP)
        .file("src/alpha.js", "export class Alpha {\n  render() {\n    return 1;\n  }\n}\n")
        .file("src/a.js", "export class Widget {}\n")
        .file(
            "src/b.js",
            "import { Alpha } from './alpha';\nexport class Widget extends Alpha {}\n",
        )
        .file("src/g.js", GADGET)
        .file(
            "src/c.js",
            "import { Gadget } from './g';\nexport function go() {\n  const x = new Gadget();\n  x.render();\n}\n",
        )
        .index();
    let got: Vec<Vec<String>> = [&seen_nowhere, &own_namesake, &baseless]
        .into_iter()
        .map(|project| callees(project.graph(), "src/c.js", "go"))
        .collect();
    assert_eq!(
        got,
        [
            vec!["src/zeta.js:Zeta::render".to_string()],
            vec!["src/alpha.js:Alpha::render".to_string()],
            Vec::new(),
        ],
        "{}\n{}\n{}",
        seen_nowhere.graph().report(),
        own_namesake.graph().report(),
        baseless.graph().report()
    );
}

/// A JavaScript value whose class another module declares (`w`, a `new
/// Widget()` of `./a`, imported from `./m`) takes no base of a `Widget`
/// the call's file declares, or of one it imports from elsewhere: a value
/// imported from another module walks no class, and the call keeps the
/// import of `w`.
#[test]
fn a_javascript_value_of_a_known_class_takes_no_namesake_s_base() {
    const ALPHA: &str = "export class Alpha {\n  draw() {\n    return 1;\n  }\n}\n";
    const ZETA: &str = "export class Zeta {\n  render() {\n    return 2;\n  }\n}\n";
    const WIDGET_A: &str =
        "import { Alpha } from './alpha';\nexport class Widget extends Alpha {}\n";
    const VALUE: &str = "import { Widget } from './a';\nexport const w = new Widget();\n";
    let own_namesake = Project::new()
        .file("package.json", APP)
        .file("src/alpha.js", ALPHA)
        .file("src/zeta.js", ZETA)
        .file("src/a.js", WIDGET_A)
        .file("src/m.js", VALUE)
        .file(
            "src/c.js",
            "import { Zeta } from './zeta';\nimport { w } from './m';\nclass Widget extends Zeta {}\nexport function go() {\n  w.render();\n}\nexport { Widget };\n",
        )
        .index();
    let imported_namesake = Project::new()
        .file("package.json", APP)
        .file("src/alpha.js", ALPHA)
        .file("src/zeta.js", ZETA)
        .file("src/a.js", WIDGET_A)
        .file(
            "src/b.js",
            "import { Zeta } from './zeta';\nexport class Widget extends Zeta {}\n",
        )
        .file("src/m.js", VALUE)
        .file(
            "src/c.js",
            "import { Widget } from './b';\nimport { w } from './m';\nexport function go() {\n  w.render();\n  return new Widget();\n}\n",
        )
        .index();
    let got: Vec<Vec<String>> = [&own_namesake, &imported_namesake]
        .into_iter()
        .map(|project| callees(project.graph(), "src/c.js", "go"))
        .collect();
    assert_eq!(
        got,
        [["src/m.js:w"], ["src/m.js:w"]],
        "{}\n{}",
        own_namesake.graph().report(),
        imported_namesake.graph().report()
    );
}

/// A JavaScript value whose class a JSX module declares (`w`, a `new
/// Widget()` of `./a`, which is `a.jsx`, imported from `./m`) walks no
/// other class of the name: the project's one JavaScript `Widget`
/// (`b.js`'s, extending `Zeta`) never answers `w.render()`, although it is
/// the only class of the name in the call's language. A value imported
/// from another module walks no class, and the call keeps the import of
/// `w`.
#[test]
fn a_javascript_value_of_a_jsx_class_walks_no_javascript_namesake() {
    let project = Project::new()
        .file("package.json", APP)
        .file(
            "src/alpha.js",
            "export class Alpha {\n  draw() {\n    return 1;\n  }\n}\n",
        )
        .file(
            "src/zeta.js",
            "export class Zeta {\n  render() {\n    return 2;\n  }\n}\n",
        )
        .file(
            "src/a.jsx",
            "import { Alpha } from './alpha';\nexport class Widget extends Alpha {}\n",
        )
        .file(
            "src/b.js",
            "import { Zeta } from './zeta';\nexport class Widget extends Zeta {}\n",
        )
        .file(
            "src/m.js",
            "import { Widget } from './a';\nexport const w = new Widget();\n",
        )
        .file(
            "src/c.js",
            "import { w } from './m';\nexport function go() {\n  w.render();\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        callees(graph, "src/c.js", "go"),
        ["src/m.js:w"],
        "{}",
        graph.report()
    );
}

/// A JavaScript value's class is walked only when the call's file, which
/// names it for a local or a field, can see that class: a `Widget` the
/// file imports from a package, or from a module whose `Widget` is a
/// function, or declares itself as a function, reaches no project class's
/// base, whether the project declares one class `Widget` or two. A value
/// imported from another module whose `Widget` is a package's or a
/// function walks no class either, as no imported value does, and keeps
/// its import.
#[test]
fn a_javascript_call_walks_only_the_class_the_naming_file_binds() {
    const ZETA: &str = "export class Zeta {\n  render() {\n    return 1;\n  }\n}\n";
    const WIDGET_A: &str = "import { Zeta } from './zeta';\nexport class Widget extends Zeta {}\n";
    const PACKAGE: &str = "{\"name\":\"app\",\"dependencies\":{\"some-pkg\":\"1.0.0\"}}\n";
    const CALL_PACKAGE: &str = "import { Widget } from 'some-pkg';\nexport function go() {\n  const w = new Widget();\n  w.render();\n}\n";
    const CALL_VALUE: &str = "import { w } from './m';\nexport function go() {\n  w.render();\n}\n";
    let with = |files: &[(&'static str, &'static str)]| {
        let mut project = Project::new()
            .file("src/zeta.js", ZETA)
            .file("src/a.js", WIDGET_A);
        for (path, text) in files {
            project = project.file(path, text);
        }
        project.index()
    };
    let projects = [
        with(&[("package.json", PACKAGE), ("src/c.js", CALL_PACKAGE)]),
        with(&[
            ("package.json", APP),
            ("src/b.js", "export class Widget {}\n"),
            ("src/c.js", CALL_PACKAGE),
        ]),
        with(&[
            ("package.json", APP),
            (
                "src/x.js",
                "export function Widget() {}\nWidget.prototype.paint = function () {};\n",
            ),
            (
                "src/c.js",
                "import { Widget } from './x';\nexport function go() {\n  const w = new Widget();\n  w.render();\n}\n",
            ),
        ]),
        with(&[
            ("package.json", APP),
            (
                "src/c.js",
                "function Widget() {}\nexport class Holder {\n  constructor() {\n    this.w = new Widget();\n  }\n  go() {\n    this.w.render();\n  }\n}\n",
            ),
        ]),
        with(&[
            ("package.json", PACKAGE),
            (
                "src/m.js",
                "import { Widget } from 'some-pkg';\nexport const w = new Widget();\n",
            ),
            ("src/c.js", CALL_VALUE),
        ]),
        with(&[
            ("package.json", APP),
            (
                "src/m.js",
                "function Widget() {}\nexport const w = new Widget();\n",
            ),
            ("src/c.js", CALL_VALUE),
        ]),
    ];
    let got: Vec<Vec<String>> = projects
        .iter()
        .map(|project| callees(project.graph(), "src/c.js", "go"))
        .collect();
    assert_eq!(
        got,
        [
            Vec::<String>::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec!["src/m.js:w".to_string()],
            vec!["src/m.js:w".to_string()],
        ],
        "{}",
        projects
            .iter()
            .map(|project| project.graph().report())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// A JavaScript value imported from another module (`w`, the `new
/// Widget()` of `./m`) walks no class's `extends`, whatever its module
/// says of `Widget`: imported from `./a`, whose `Widget` extends `Zeta`,
/// forwarded from `./a` by a barrel, or neither imported nor declared with
/// `./a`'s the only class of the name. The call keeps the import of `w`.
#[test]
fn a_javascript_value_imported_from_another_module_walks_no_base() {
    const ZETA: &str = "export class Zeta {\n  render() {\n    return 1;\n  }\n}\n";
    const WIDGET_A: &str = "import { Zeta } from './zeta';\nexport class Widget extends Zeta {}\n";
    const CALL_VALUE: &str = "import { w } from './m';\nexport function go() {\n  w.render();\n}\n";
    let with = |files: &[(&'static str, &'static str)]| {
        let mut project = Project::new()
            .file("package.json", APP)
            .file("src/zeta.js", ZETA)
            .file("src/a.js", WIDGET_A)
            .file("src/c.js", CALL_VALUE);
        for (path, text) in files {
            project = project.file(path, text);
        }
        project.index()
    };
    let projects = [
        with(&[(
            "src/m.js",
            "import { Widget } from './a';\nexport const w = new Widget();\n",
        )]),
        with(&[
            ("src/w.js", "export { Widget } from './a';\n"),
            (
                "src/m.js",
                "import { Widget } from './w';\nexport const w = new Widget();\n",
            ),
        ]),
        with(&[("src/m.js", "export const w = new Widget();\n")]),
    ];
    let got: Vec<Vec<String>> = projects
        .iter()
        .map(|project| callees(project.graph(), "src/c.js", "go"))
        .collect();
    assert_eq!(
        got,
        [["src/m.js:w"], ["src/m.js:w"], ["src/m.js:w"]],
        "{}",
        projects
            .iter()
            .map(|project| project.graph().report())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// A JavaScript value imported from another module walks no base when
/// that module imports its type back from the call's own file: `./m`'s
/// `w` is a `new Widget()` of `./c`'s `Widget`, which extends `Zeta`. The
/// class is the call file's, but the value's module names it, so the call
/// keeps the import of `w`.
#[test]
fn a_javascript_value_imported_through_a_cycle_walks_no_base() {
    let project = Project::new()
        .file("package.json", APP)
        .file(
            "src/zeta.js",
            "export class Zeta {\n  render() {\n    return 1;\n  }\n}\n",
        )
        .file(
            "src/alpha.js",
            "export class Alpha {\n  render() {\n    return 2;\n  }\n}\n",
        )
        .file(
            "src/a.js",
            "import { Alpha } from './alpha';\nexport class Widget extends Alpha {}\n",
        )
        .file(
            "src/c.js",
            "import { w } from './m';\nimport { Zeta } from './zeta';\nexport class Widget extends Zeta {}\nexport function go() {\n  w.render();\n}\n",
        )
        .file(
            "src/m.js",
            "import { Widget } from './c';\nexport const w = new Widget();\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        callees(graph, "src/c.js", "go"),
        ["src/m.js:w"],
        "{}",
        graph.report()
    );
}

/// A JavaScript value awaited from a TypeScript function (`await make()`,
/// `./factory.ts` imported with its extension) walks no base: `make`'s
/// `Promise<Widget>` names the `Widget` its own module imports, `./a`'s,
/// which extends `Zeta`, and the call's file names no type. The call keeps
/// `make` alone. A method the awaited class declares itself is still
/// reached, and a TypeScript call of the walking shape walks no base
/// either (KEEP-RUST, as `a_typescript_awaited_value_walks_no_base`:
/// colby climbs to `Zeta::render`).
#[test]
fn a_javascript_awaited_value_walks_no_base() {
    const FACTORY: &str = "import { Widget } from './a';\nexport async function make(): Promise<Widget> {\n  return new Widget();\n}\n";
    const AWAIT_JS: &str = "import { make } from './factory.ts';\nexport async function go() {\n  const w = await make();\n  w.render();\n}\n";
    let walking = Project::new()
        .file("package.json", APP)
        .file(
            "src/zeta.js",
            "export class Zeta {\n  render() {\n    return 1;\n  }\n}\n",
        )
        .file(
            "src/alpha.js",
            "export class Alpha {\n  render() {\n    return 2;\n  }\n}\n",
        )
        .file(
            "src/a.js",
            "import { Zeta } from './zeta';\nexport class Widget extends Zeta {}\n",
        )
        .file(
            "src/b.js",
            "import { Alpha } from './alpha';\nexport class Widget extends Alpha {}\n",
        )
        .file("src/factory.ts", FACTORY)
        .file("src/c.js", AWAIT_JS)
        .index();
    let own = Project::new()
        .file("package.json", APP)
        .file(
            "src/a.js",
            "export class Widget {\n  render() {\n    return 3;\n  }\n}\n",
        )
        .file(
            "src/b.js",
            "export class Widget {\n  render() {\n    return 4;\n  }\n}\n",
        )
        .file("src/factory.ts", FACTORY)
        .file("src/c.js", AWAIT_JS)
        .index();
    let typescript = Project::new()
        .file("package.json", APP)
        .file(
            "src/zeta.ts",
            "export class Zeta {\n  render() {\n    return 1;\n  }\n}\n",
        )
        .file(
            "src/a.ts",
            "import { Zeta } from './zeta';\nexport class Widget extends Zeta {}\n",
        )
        .file("src/factory.ts", FACTORY)
        .file(
            "src/c.ts",
            "import { make } from './factory';\nexport async function go() {\n  const w = await make();\n  w.render();\n}\n",
        )
        .index();
    let got = [
        callees(walking.graph(), "src/c.js", "go"),
        callees(own.graph(), "src/c.js", "go"),
        callees(typescript.graph(), "src/c.ts", "go"),
    ];
    assert_eq!(
        got,
        [
            vec!["src/factory.ts:make"],
            vec!["src/a.js:Widget::render", "src/factory.ts:make"],
            vec!["src/factory.ts:make"],
        ],
        "{}\n{}\n{}",
        walking.graph().report(),
        own.graph().report(),
        typescript.graph().report()
    );
}

/// A JavaScript file that both imports `Widget` (`./a`'s, extending
/// `Zeta`) and declares a class `Widget` of its own (here inside another
/// function) walks no class for a typed local `new Widget()`: which
/// `Widget` the local has is not known from the file's names alone, so
/// `w.render()` reaches neither the imported class's base nor any other.
#[test]
fn a_javascript_call_whose_file_imports_and_declares_its_type_walks_nothing() {
    let project = Project::new()
        .file("package.json", APP)
        .file(
            "src/zeta.js",
            "export class Zeta {\n  render() {\n    return 2;\n  }\n}\n",
        )
        .file(
            "src/a.js",
            "import { Zeta } from './zeta';\nexport class Widget extends Zeta {}\n",
        )
        .file(
            "src/c.js",
            "import { Widget } from './a';\nfunction local() {\n  class Widget {}\n  return new Widget();\n}\nexport function go() {\n  const w = new Widget();\n  w.render();\n  return local;\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        callees(graph, "src/c.js", "go"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
}

const TS_ZETA: &str = "export class Zeta {\n  render() {\n    return 1;\n  }\n}\n";
const TS_WIDGET_OVER_ZETA: &str =
    "import { Zeta } from './zeta';\nexport class Widget extends Zeta {}\n";
const TS_OWN_WIDGET: &str = "export class Widget {\n  render() {\n    return 3;\n  }\n}\n";

/// KEEP-RUST: a TypeScript, TSX, Vue or Svelte value imported from another
/// module (`w`, the `new Widget()` of `./m`) walks no class's `extends`,
/// as a JavaScript one does (colby walks from the class the value's module
/// names): that module imports `Widget` from `./a`, whose `Widget` extends
/// `Zeta`, forwards it through a barrel, or imports it back from the call's
/// own file. The call keeps the import of `w`. A method the class declares
/// itself is still reached.
#[test]
fn a_typescript_value_imported_from_another_module_walks_no_base() {
    const VALUE_OF_A: &str = "import { Widget } from './a';\nexport const w = new Widget();\n";
    const CALL_TS: &str = "import { w } from './m';\nexport function go() {\n  w.render();\n}\n";
    let with = |files: &[(&'static str, &'static str)]| {
        let mut project = Project::new()
            .file("package.json", APP)
            .file("src/zeta.ts", TS_ZETA);
        for (path, text) in files {
            project = project.file(path, text);
        }
        project.index()
    };
    let cases = [
        (
            with(&[
                ("src/a.ts", TS_WIDGET_OVER_ZETA),
                ("src/m.ts", VALUE_OF_A),
                ("src/c.ts", CALL_TS),
            ]),
            "src/c.ts",
        ),
        (
            with(&[
                ("src/a.ts", TS_WIDGET_OVER_ZETA),
                ("src/w.ts", "export { Widget } from './a';\n"),
                (
                    "src/m.ts",
                    "import { Widget } from './w';\nexport const w = new Widget();\n",
                ),
                ("src/c.ts", CALL_TS),
            ]),
            "src/c.ts",
        ),
        (
            with(&[
                (
                    "src/m.ts",
                    "import { Widget } from './c';\nexport const w = new Widget();\n",
                ),
                (
                    "src/c.ts",
                    "import { w } from './m';\nimport { Zeta } from './zeta';\nexport class Widget extends Zeta {}\nexport function go() {\n  w.render();\n}\n",
                ),
            ]),
            "src/c.ts",
        ),
        (
            with(&[
                ("src/a.ts", TS_WIDGET_OVER_ZETA),
                ("src/m.ts", VALUE_OF_A),
                ("src/c.tsx", CALL_TS),
            ]),
            "src/c.tsx",
        ),
        (
            with(&[
                ("src/a.ts", TS_WIDGET_OVER_ZETA),
                ("src/m.ts", VALUE_OF_A),
                (
                    "src/C.vue",
                    "<script lang=\"ts\">\nimport { w } from './m';\nexport function go() {\n  w.render();\n}\n</script>\n<template><div /></template>\n",
                ),
            ]),
            "src/C.vue",
        ),
        (
            with(&[
                ("src/a.ts", TS_WIDGET_OVER_ZETA),
                ("src/m.ts", VALUE_OF_A),
                (
                    "src/C.svelte",
                    "<script lang=\"ts\">\nimport { w } from './m';\nfunction go() {\n  w.render();\n}\n</script>\n<div></div>\n",
                ),
            ]),
            "src/C.svelte",
        ),
        (
            with(&[
                ("src/a.ts", TS_OWN_WIDGET),
                ("src/m.ts", VALUE_OF_A),
                ("src/c.ts", CALL_TS),
            ]),
            "src/c.ts",
        ),
    ];
    let got: Vec<Vec<String>> = cases
        .iter()
        .map(|(project, file)| callees(project.graph(), file, "go"))
        .collect();
    assert_eq!(
        got,
        [
            ["src/m.ts:w"],
            ["src/m.ts:w"],
            ["src/m.ts:w"],
            ["src/m.ts:w"],
            ["src/m.ts:w"],
            ["src/m.ts:w"],
            ["src/a.ts:Widget::render"],
        ],
        "{}",
        cases
            .iter()
            .map(|(project, _)| project.graph().report())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// The same when the value's class is declared in the call's own language
/// (`a.tsx` for a `.tsx` call, a Vue or Svelte script for a Vue or Svelte
/// call), where the walk by a type's name, which takes only classes of the
/// call's language, would find it: the imported value still walks no base
/// and keeps the import of `w`.
#[test]
fn a_value_imported_from_another_module_of_a_class_in_the_call_s_language_walks_no_base() {
    let with = |files: [(&'static str, &'static str); 3]| {
        let mut project = Project::new()
            .file("package.json", APP)
            .file("src/zeta.ts", TS_ZETA);
        for (path, text) in files {
            project = project.file(path, text);
        }
        project.index()
    };
    let cases = [
        (
            with([
                ("src/a.tsx", TS_WIDGET_OVER_ZETA),
                (
                    "src/m.ts",
                    "import { Widget } from './a';\nexport const w = new Widget();\n",
                ),
                (
                    "src/c.tsx",
                    "import { w } from './m';\nexport function go() {\n  w.render();\n}\n",
                ),
            ]),
            "src/c.tsx",
        ),
        (
            with([
                (
                    "src/W.vue",
                    "<script lang=\"ts\">\nimport { Zeta } from './zeta';\nexport class Widget extends Zeta {}\n</script>\n<template><div /></template>\n",
                ),
                (
                    "src/m.ts",
                    "import { Widget } from './W.vue';\nexport const w = new Widget();\n",
                ),
                (
                    "src/C.vue",
                    "<script lang=\"ts\">\nimport { w } from './m';\nexport function go() {\n  w.render();\n}\n</script>\n<template><div /></template>\n",
                ),
            ]),
            "src/C.vue",
        ),
        (
            with([
                (
                    "src/W.svelte",
                    "<script context=\"module\" lang=\"ts\">\nimport { Zeta } from './zeta';\nexport class Widget extends Zeta {}\n</script>\n<div></div>\n",
                ),
                (
                    "src/m.ts",
                    "import { Widget } from './W.svelte';\nexport const w = new Widget();\n",
                ),
                (
                    "src/C.svelte",
                    "<script lang=\"ts\">\nimport { w } from './m';\nfunction go() {\n  w.render();\n}\n</script>\n<div></div>\n",
                ),
            ]),
            "src/C.svelte",
        ),
    ];
    let got: Vec<Vec<String>> = cases
        .iter()
        .map(|(project, file)| callees(project.graph(), file, "go"))
        .collect();
    assert_eq!(
        got,
        [["src/m.ts:w"], ["src/m.ts:w"], ["src/m.ts:w"]],
        "{}",
        cases
            .iter()
            .map(|(project, _)| project.graph().report())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// KEEP-RUST: a TypeScript, TSX, Vue or Svelte value awaited from another
/// module's function (`await make()`, `make(): Promise<Widget>` with the
/// `Widget` its module imports from `./a`, over `Zeta`) walks no base, as
/// a JavaScript one does (colby walks from the return annotation's class).
/// The call keeps `make` alone; a method the awaited class declares itself
/// is still reached.
#[test]
fn a_typescript_awaited_value_walks_no_base() {
    const FACTORY: &str = "import { Widget } from './a';\nexport async function make(): Promise<Widget> {\n  return new Widget();\n}\n";
    const AWAIT_TS: &str = "import { make } from './factory';\nexport async function go() {\n  const w = await make();\n  w.render();\n}\n";
    let with = |widget: &'static str, call: (&'static str, &'static str)| {
        Project::new()
            .file("package.json", APP)
            .file("src/zeta.ts", TS_ZETA)
            .file("src/a.ts", widget)
            .file("src/factory.ts", FACTORY)
            .file(call.0, call.1)
            .index()
    };
    let cases = [
        (
            with(TS_WIDGET_OVER_ZETA, ("src/c.ts", AWAIT_TS)),
            "src/c.ts",
        ),
        (
            with(TS_WIDGET_OVER_ZETA, ("src/c.tsx", AWAIT_TS)),
            "src/c.tsx",
        ),
        (
            with(
                TS_WIDGET_OVER_ZETA,
                (
                    "src/C.vue",
                    "<script lang=\"ts\">\nimport { make } from './factory';\nexport async function go() {\n  const w = await make();\n  w.render();\n}\n</script>\n<template><div /></template>\n",
                ),
            ),
            "src/C.vue",
        ),
        (
            with(
                TS_WIDGET_OVER_ZETA,
                (
                    "src/C.svelte",
                    "<script lang=\"ts\">\nimport { make } from './factory';\nasync function go() {\n  const w = await make();\n  w.render();\n}\n</script>\n<div></div>\n",
                ),
            ),
            "src/C.svelte",
        ),
        (with(TS_OWN_WIDGET, ("src/c.ts", AWAIT_TS)), "src/c.ts"),
    ];
    let got: Vec<Vec<String>> = cases
        .iter()
        .map(|(project, file)| callees(project.graph(), file, "go"))
        .collect();
    assert_eq!(
        got,
        [
            vec!["src/factory.ts:make"],
            vec!["src/factory.ts:make"],
            vec!["src/factory.ts:make"],
            vec!["src/factory.ts:make"],
            vec!["src/a.ts:Widget::render", "src/factory.ts:make"],
        ],
        "{}",
        cases
            .iter()
            .map(|(project, _)| project.graph().report())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// A TypeScript or TSX value awaited from a function the call's own file
/// declares (`async function make(): Promise<Widget>` beside `go`) walks the
/// awaited type's bases, as a typed local of that file does: the file
/// declares `Widget extends Zeta` with `Zeta` imported, or imports a
/// `Widget` from `./a` that extends `Zeta`, and `w.render()` reaches
/// `Zeta::render`; an interface the file declares, `ILocalReceiver extends
/// IDisposable`, reaches the imported `IDisposable::dispose` (upstream's
/// "the supertype the interface extends" with `startReceiver` beside the
/// call). What the walk reads is the call's own file, what its imports
/// lead to and the classes' `extends` edges. A function of another module
/// whose annotation names the call file's own class, imported back, is no
/// such function: that value walks no base (KEEP-RUST, as
/// `a_typescript_awaited_value_walks_no_base`).
#[test]
fn a_typescript_value_awaited_from_the_call_file_s_own_function_walks_its_base() {
    const LOCAL_FACTORY: &str = "import { Zeta } from './zeta';\nclass Widget extends Zeta {}\nasync function make(): Promise<Widget> {\n  return new Widget();\n}\nexport async function go() {\n  const w = await make();\n  w.render();\n}\n";
    let declared = |zeta: &str, call: &str| {
        Project::new()
            .file("package.json", APP)
            .file(zeta, TS_ZETA)
            .file(call, LOCAL_FACTORY)
            .index()
    };
    let cases = [
        (declared("src/zeta.ts", "src/c.ts"), "src/c.ts", "go"),
        (declared("src/zeta.tsx", "src/c.tsx"), "src/c.tsx", "go"),
        (
            Project::new()
                .file("package.json", APP)
                .file("src/zeta.ts", TS_ZETA)
                .file("src/a.ts", TS_WIDGET_OVER_ZETA)
                .file(
                    "src/c.ts",
                    "import { Widget } from './a';\nasync function make(): Promise<Widget> {\n  return new Widget();\n}\nexport async function go() {\n  const w = await make();\n  w.render();\n}\n",
                )
                .index(),
            "src/c.ts",
            "go",
        ),
        (
            Project::new()
                .file("package.json", APP)
                .file(
                    "src/base/lifecycle.ts",
                    "export interface IDisposable {\n  dispose(): void;\n}\n",
                )
                .file(
                    "src/run.ts",
                    "import { IDisposable } from './base/lifecycle';\ninterface ILocalReceiver extends IDisposable {\n  readonly port: number;\n}\nasync function startReceiver(port: number): Promise<ILocalReceiver> {\n  return { port, dispose() {} };\n}\nexport async function run(): Promise<void> {\n  const receiver = await startReceiver(0);\n  receiver.dispose();\n}\n",
                )
                .index(),
            "src/run.ts",
            "run",
        ),
        (
            Project::new()
                .file("package.json", APP)
                .file("src/zeta.ts", TS_ZETA)
                .file(
                    "src/factory.ts",
                    "import { Widget } from './c';\nexport async function make(): Promise<Widget> {\n  return new Widget();\n}\n",
                )
                .file(
                    "src/c.ts",
                    "import { make } from './factory';\nimport { Zeta } from './zeta';\nexport class Widget extends Zeta {}\nexport async function go() {\n  const w = await make();\n  w.render();\n}\n",
                )
                .index(),
            "src/c.ts",
            "go",
        ),
    ];
    let got: Vec<Vec<String>> = cases
        .iter()
        .map(|(project, file, function)| callees(project.graph(), file, function))
        .collect();
    assert_eq!(
        got,
        [
            vec!["src/c.ts:make", "src/zeta.ts:Zeta::render"],
            vec!["src/c.tsx:make", "src/zeta.tsx:Zeta::render"],
            vec!["src/c.ts:make", "src/zeta.ts:Zeta::render"],
            vec![
                "src/base/lifecycle.ts:IDisposable::dispose",
                "src/run.ts:startReceiver"
            ],
            vec!["src/factory.ts:make"],
        ],
        "{}",
        cases
            .iter()
            .map(|(project, _, _)| project.graph().report())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// The negatives an interface's `extends` keeps: two modules each declaring
/// an interface of the name, the file's import picks; a name another module
/// exports, unimported, links nothing; `implements ns.Other<number>` with no
/// `ns` binding stays unresolved under its qualified name; and a type the
/// package exports never reaches the project's namesake.
#[test]
fn an_interface_extends_takes_only_what_the_file_can_name() {
    let project = Project::new()
        .file("package.json", "{\"name\":\"app\",\"dependencies\":{\"pkg\":\"^1.0.0\"}}\n")
        .file("src/a.ts", "export interface Base {\n  a(): void;\n}\n")
        .file("src/b.ts", "export interface Base {\n  b(): void;\n}\nexport interface Loose {}\n")
        .file("src/pkg-namesake.ts", "export interface Props {}\n")
        .file(
            "src/c.ts",
            "import { Base } from './b';\nimport type { Props } from 'pkg';\nexport interface FromB extends Base {}\nexport interface Unbound extends Loose {}\nexport interface Mine extends Props {}\nexport class Qualified implements ns.Other<number> {}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        supertypes(graph, "src/c.ts", "FromB"),
        ["extends src/b.ts:Base"],
        "{report}"
    );
    assert_eq!(
        supertypes(graph, "src/c.ts", "Unbound"),
        Vec::<String>::new(),
        "{report}"
    );
    assert_eq!(
        supertypes(graph, "src/c.ts", "Mine"),
        Vec::<String>::new(),
        "{report}"
    );
    assert_eq!(
        supertypes(graph, "src/c.ts", "Qualified"),
        Vec::<String>::new(),
        "{report}"
    );
    assert_eq!(
        graph
            .unresolved_matching("class Qualified", "implements", "ns.Other")
            .len(),
        1,
        "{report}"
    );
}

/// A class another module declares is no guess either: a module's bare
/// supertype it doesn't import is its own declaration or a global one in
/// the name-insensitive fallback too (upstream `matchFuzzy`, #2726). An
/// interface over that class, a JavaScript module's class, a TypeScript
/// class over a project `HTMLElement` link none, and a call through the
/// interface reaches no method of the class.
#[test]
fn an_unimported_supertype_reaches_no_class_of_another_module() {
    let project = Project::new()
        .file("package.json", APP)
        .file("src/b.ts", "export class Shape {\n  area(): number {\n    return 1;\n  }\n}\n")
        .file(
            "src/game.ts",
            "export class Renderer {\n  paint(): void {}\n}\nexport class HTMLElement {}\n",
        )
        .file(
            "src/c.ts",
            "export interface Named extends Shape {}\nexport interface Ctx extends Renderer {}\nexport class Panel extends HTMLElement {}\nexport function use(c: Ctx): void {\n  c.paint();\n}\n",
        )
        .file("js/w.js", "export class Widget extends Renderer {}\n")
        .index();
    let graph = project.graph();
    let report = graph.report();
    for (file, name) in [
        ("src/c.ts", "Named"),
        ("src/c.ts", "Ctx"),
        ("src/c.ts", "Panel"),
        ("js/w.js", "Widget"),
    ] {
        assert_eq!(
            supertypes(graph, file, name),
            Vec::<String>::new(),
            "{file} {name}\n{report}"
        );
    }
    assert_eq!(
        callees(graph, "src/c.ts", "use"),
        Vec::<String>::new(),
        "{report}"
    );
}

/// Upstream `generic-supertypes.test.ts`, its TypeScript case (`8f8f04b7`):
/// `implements Store<string>` names `Store`, beside a plain interface.
#[test]
fn a_typescript_class_implements_a_parameterized_interface() {
    let project = Project::new()
        .file(
            "src/store.ts",
            "export interface Store<T> { save(entity: T): void }
export interface Named { name: string }
export class MapStore implements Store<string>, Named {
  name = 'map';
  save(entity: string) {}
}
",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        supertypes(graph, "src/store.ts", "MapStore"),
        [
            "implements src/store.ts:Named",
            "implements src/store.ts:Store"
        ],
        "{}",
        graph.report()
    );
}

/// The classes of upstream `js-static-override-dispatch`'s fixture
/// (`68fcf2f1`), one file's text.
fn override_classes() -> String {
    [
        "class B { s() {} }",
        "class A extends B { static s() {} }",
        "class StaticBase { static t() {} }",
        "class InstanceDerived extends StaticBase { t() {} }",
        "class SB { static make() {} }",
        "class SD extends SB { static make() {} }",
        "class IB { go() {} }",
        "class ID extends IB { go() {} }",
        "class Mixed { static m() {} m() {} }",
        "class StaticOnly extends Mixed { static m() {} }",
        "class InstanceOnly extends Mixed { m() {} }",
        "class Both extends IB { static go() {} go() {} }",
        "class FieldBase { run = () => {}; static start = () => {}; }",
        "class FieldDerived extends FieldBase { static run = () => {}; start = () => {}; }",
        "",
    ]
    .join("\n")
}

/// The override-dispatch fixture of upstream `js-static-override-dispatch`
/// (`68fcf2f1`, its `classes.js`) and the smaller variant D recorded: a
/// JavaScript class extends its base as the same TypeScript class does, a
/// member-expression base is a reference by its written name, and a mixin
/// call is no supertype.
#[test]
fn a_javascript_class_extends_its_base() {
    let classes = override_classes();
    let project = Project::new()
        .file("package.json", APP)
        .file("src/classes.ts", &classes)
        .file("src/classes.js", &classes)
        .file("src/classes.jsx", &classes)
        .file("src/mod.js", "export class P2 { go() {} }\nexport class Q2 extends P2 { go() {} }\n")
        .file("src/plain.js", "class P { go() {} }\nclass Q extends P { go() {} }\n")
        .file(
            "src/mixins.js",
            "import * as ns from './ns';\nclass Base { run() {} }\nfunction mixin(Inner) { return Inner; }\nclass Mixed extends mixin(Base) { run() {} }\nclass Qualified extends ns.Remote { run() {} }\n",
        )
        .file("src/ns.js", "export class Remote { run() {} }\n")
        .index();
    let graph = project.graph();
    let report = graph.report();
    let subclasses = [
        ("A", "B"),
        ("InstanceDerived", "StaticBase"),
        ("SD", "SB"),
        ("ID", "IB"),
        ("StaticOnly", "Mixed"),
        ("InstanceOnly", "Mixed"),
        ("Both", "IB"),
        ("FieldDerived", "FieldBase"),
    ];
    for file in ["src/classes.ts", "src/classes.js", "src/classes.jsx"] {
        for (sub, base) in subclasses {
            assert_eq!(
                supertypes(graph, file, sub),
                [format!("extends {file}:{base}")],
                "{file} {sub}\n{report}"
            );
        }
    }
    // A JavaScript file pairs overrides as the TypeScript one does (the
    // static half is upstream #2761's, a later package's).
    let in_ts = overrides(graph, "src/classes.ts");
    assert!(in_ts.contains(&"IB::go -> ID::go".to_string()), "{report}");
    assert_eq!(overrides(graph, "src/classes.js"), in_ts, "{report}");
    // D's variant: an exported and a plain JavaScript subclass.
    assert_eq!(
        supertypes(graph, "src/mod.js", "Q2"),
        ["extends src/mod.js:P2"],
        "{report}"
    );
    assert_eq!(
        supertypes(graph, "src/plain.js", "Q"),
        ["extends src/plain.js:P"],
        "{report}"
    );
    assert_eq!(
        overrides(graph, "src/mod.js"),
        ["P2::go -> Q2::go"],
        "{report}"
    );
    assert_eq!(
        overrides(graph, "src/plain.js"),
        ["P::go -> Q::go"],
        "{report}"
    );
    // A mixin call is no supertype; a member expression is one, by its
    // written name.
    assert_eq!(
        supertypes(graph, "src/mixins.js", "Mixed"),
        Vec::<String>::new(),
        "{report}"
    );
    assert!(
        graph
            .unresolved
            .iter()
            .all(|r| !(r.reference_kind == "extends"
                && r.file_path == "src/mixins.js"
                && r.reference_name.contains("mixin"))),
        "{report}"
    );
    assert_edge!(graph, "class Qualified" => extends => "class Remote");
}

/// A `.jsx` file's classes, which extend their bases as a `.js` file's do,
/// pair overrides as the TypeScript file does.
#[test]
#[ignore = "B-TS2: the override pass covers tsx and jsx"]
fn a_jsx_class_pairs_overrides_as_typescript_does() {
    let classes = override_classes();
    let project = Project::new()
        .file("package.json", APP)
        .file("src/classes.ts", &classes)
        .file("src/classes.jsx", &classes)
        .index();
    let graph = project.graph();
    assert_eq!(
        overrides(graph, "src/classes.jsx"),
        overrides(graph, "src/classes.ts"),
        "{}",
        graph.report()
    );
}

/// Upstream `ts-abstract-methods.test.ts`: an abstract method is a method of
/// its class, and a call through a field of the abstract type links to it,
/// never to the implementing class's namesake.
#[test]
fn a_typescript_abstract_method_is_a_method_of_its_class() {
    let project = Project::new()
        .file("package.json", APP)
        .file(
            "src/abstractions/api.service.ts",
            "export abstract class ApiService {\n  abstract send(method: string, path: string): Promise<unknown>;\n  protected abstract nativeFetch(request: Request): Promise<Response>;\n  ping() {\n    return 1;\n  }\n}\n",
        )
        .file(
            "src/services/api.service.ts",
            "import { ApiService as ApiServiceAbstraction } from '../abstractions/api.service';\nexport class ApiService implements ApiServiceAbstraction {\n  send(method: string, path: string) {\n    return Promise.resolve(method + path);\n  }\n  nativeFetch(request: Request) {\n    return fetch(request);\n  }\n  ping() {\n    return 2;\n  }\n}\n",
        )
        .file(
            "src/app/sync.ts",
            "import { ApiService } from '../abstractions/api.service';\nexport class SyncService {\n  constructor(private readonly apiService: ApiService) {}\n  run() {\n    return this.apiService.send('GET', '/sync');\n  }\n}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    let mut declared: Vec<String> = graph
        .nodes
        .iter()
        .filter(|n| {
            n.file_path == "src/abstractions/api.service.ts"
                && matches!(n.kind.as_str(), "method" | "function")
        })
        .map(|n| format!("{} {}", n.kind, n.qualified_name))
        .collect();
    declared.sort();
    assert_eq!(
        declared,
        [
            "method ApiService::nativeFetch",
            "method ApiService::ping",
            "method ApiService::send"
        ],
        "{report}"
    );
    let run = graph
        .nodes
        .iter()
        .find(|n| n.file_path == "src/app/sync.ts" && n.qualified_name == "SyncService::run")
        .expect("SyncService::run");
    let calls: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| e.source == run.id && e.kind == "calls")
        .filter_map(|e| graph.node(&e.target))
        .map(|t| format!("{}::{}", t.file_path, t.qualified_name))
        .collect();
    assert_eq!(
        calls,
        ["src/abstractions/api.service.ts::ApiService::send"],
        "{report}"
    );
    // The override pass reaches the implementation from the abstract method.
    assert_eq!(
        overrides(graph, "src/abstractions/api.service.ts"),
        [
            "ApiService::nativeFetch -> ApiService::nativeFetch",
            "ApiService::ping -> ApiService::ping",
            "ApiService::send -> ApiService::send"
        ],
        "{report}"
    );
}

/// vscode's lifecycle wrappers, the `Emitter` the app imports, and a decoy
/// `Emitter` nearer the app (upstream `LIFECYCLE`).
fn lifecycle(project: Project) -> Project {
    project
        .file("package.json", APP)
        .file(
            "src/base/lifecycle.ts",
            "export interface IDisposable {\n  dispose(): void;\n}\nexport class DisposableStore implements IDisposable {\n  add<T extends IDisposable>(o: T): T {\n    return o;\n  }\n  dispose() {}\n}\nexport abstract class Disposable implements IDisposable {\n  protected readonly _store = new DisposableStore();\n  protected _register<T extends IDisposable>(o: T): T {\n    return this._store.add(o);\n  }\n  dispose() {}\n}\n",
        )
        .file(
            "src/base/event.ts",
            "export class Emitter<T> {\n  fire(event?: T) {\n    return event;\n  }\n  dispose() {}\n}\n",
        )
        .file(
            "src/app/legacy/event.ts",
            "export class Emitter {\n  fire() {\n    return 0;\n  }\n  dispose() {}\n}\n",
        )
}

/// `<source file> -> <target file>:<qualified name>` of every call edge to a
/// method named `name`, sorted.
fn calls_to(graph: &Graph, name: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| e.kind == "calls")
        .filter_map(|e| Some((graph.node(&e.source)?, graph.node(&e.target)?)))
        .filter(|(_, target)| target.name == name && target.kind == "method")
        .map(|(source, target)| {
            format!(
                "{} -> {}:{}",
                source.file_path, target.file_path, target.qualified_name
            )
        })
        .collect();
    out.sort();
    out
}

/// Upstream `ts-generic-class-heads.test.ts`: a class whose head constrains
/// a type parameter extends the class after its type parameters, for a
/// wrapper it inherits.
#[test]
#[ignore = "B-TS4: a field a wrapper sets (`this._register(new Emitter())`) is typed by the wrapped class there"]
fn a_constrained_class_head_extends_the_class_after_its_type_parameters_for_a_wrapper() {
    let wrapper = lifecycle(Project::new())
        .file(
            "src/app/pane.ts",
            "import { Disposable } from '../base/lifecycle';\nexport abstract class Pane<MementoType extends object = object> extends Disposable {\n  protected memento?: MementoType;\n}\n",
        )
        .file(
            "src/app/editor.ts",
            "import { Pane } from './pane';\nimport { Emitter } from '../base/event';\nexport class Editor extends Pane<{ zoom: number }> {\n  private readonly _onDidChange = this._register(new Emitter<void>());\n  run() {\n    this._onDidChange.fire();\n  }\n}\n",
        )
        .index();
    assert_eq!(
        calls_to(wrapper.graph(), "fire"),
        ["src/app/editor.ts -> src/base/event.ts:Emitter::fire"],
        "{}",
        wrapper.graph().report()
    );
}

/// The same for a field the class inherits, not the constraint's class's.
#[test]
#[ignore = "B-TS4: a `this` field is looked up on the base classes there"]
fn a_constrained_class_head_extends_the_class_after_its_type_parameters_for_a_field() {
    let field = Project::new()
        .file("package.json", APP)
        .file("src/store.ts", "export class Store {\n  add(v: number) {\n    return v;\n  }\n}\n")
        // The constraint's class declares a `store` of another type with an `add`.
        .file(
            "src/part.ts",
            "export class Ledger {\n  add(v: number) {\n    return -v;\n  }\n}\nexport class Part {\n  protected readonly store = new Ledger();\n}\n",
        )
        .file(
            "src/root.ts",
            "import { Store } from './store';\nexport class Root {\n  protected readonly store = new Store();\n}\n",
        )
        .file(
            "src/parts.ts",
            "import { Part } from './part';\nimport { Root } from './root';\nexport class Parts<T extends Part, MementoType extends object = object> extends Root {\n  protected parts: T[] = [];\n}\n",
        )
        .file(
            "src/main.ts",
            "import { Parts } from './parts';\nimport { Part } from './part';\nexport class MainParts extends Parts<Part> {\n  run() {\n    return this.store.add(1);\n  }\n}\n",
        )
        .index();
    assert_eq!(
        calls_to(field.graph(), "add")
            .into_iter()
            .filter(|c| c.starts_with("src/main.ts"))
            .collect::<Vec<_>>(),
        ["src/main.ts -> src/store.ts:Store::add"],
        "{}",
        field.graph().report()
    );
}

/// The same over a head that runs over several lines, below a decorator,
/// with an arrow type in a constraint.
#[test]
#[ignore = "B-TS4: a field a wrapper sets (`this._register(new Emitter())`) is typed by the wrapped class there"]
fn a_constrained_class_head_over_several_lines_below_a_decorator() {
    let decorated = lifecycle(Project::new())
        .file(
            "src/app/decorate.ts",
            "export function Decorate(options: object) {\n  return (target: unknown) => target;\n}\n",
        )
        .file(
            "src/app/view.ts",
            "import { Disposable } from '../base/lifecycle';\nimport { Decorate } from './decorate';\n@Decorate({ host: { class: 'view' } })\nexport class View<\n  Render extends (value: string) => void,\n  State extends object = object\n>\n  extends Disposable {\n  protected render?: Render;\n}\n",
        )
        .file(
            "src/app/panel.ts",
            "import { View } from './view';\nimport { Emitter } from '../base/event';\nexport class Panel extends View<(value: string) => void> {\n  private readonly _onDidShow = this._register(new Emitter<void>());\n  show() {\n    this._onDidShow.fire();\n  }\n}\n",
        )
        .index();
    assert_eq!(
        calls_to(decorated.graph(), "fire"),
        ["src/app/panel.ts -> src/base/event.ts:Emitter::fire"],
        "{}",
        decorated.graph().report()
    );
}

/// A call through a class name walks the supertypes the class heads name,
/// read from source: `class User<T extends Base> extends Real` extends
/// `Real`, not its type parameter's constraint, in TypeScript and in a head
/// that spreads its type parameters over lines; a JavaScript class's
/// `extends` is read the same.
#[test]
fn a_call_through_a_class_name_reads_the_head_past_its_type_parameters() {
    let classes = |base: &str, real: &str| {
        format!(
            "export class {base} {{\n  static create(): number {{\n    return 1;\n  }}\n}}\nexport class {real} {{\n  static create(): number {{\n    return 2;\n  }}\n}}\n"
        )
    };
    let project = Project::new()
        .file("package.json", APP)
        .file(
            "src/one.ts",
            &format!("{}export class User<T extends Base> extends Real {{}}\nexport function make(): number {{\n  return User.create();\n}}\n", classes("Base", "Real")),
        )
        .file(
            "src/lines.ts",
            &format!("{}export class Spread<\n  T extends Base2,\n  U extends Base2 = Base2\n>\n  extends Real2 {{}}\nexport function spread(): number {{\n  return Spread.create();\n}}\n", classes("Base2", "Real2")),
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        callees(graph, "src/one.ts", "make"),
        ["src/one.ts:Real::create"],
        "{report}"
    );
    assert_eq!(
        callees(graph, "src/lines.ts", "spread"),
        ["src/lines.ts:Real2::create"],
        "{report}"
    );
    assert_no_edge!(graph, "function make" => calls => "method Base::create @src/one.ts");
}
