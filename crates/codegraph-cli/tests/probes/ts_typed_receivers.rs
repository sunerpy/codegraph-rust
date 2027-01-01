//! A TypeScript or JavaScript call on a typed receiver resolves through the
//! type the call can see:
//!
//! - of several classes sharing a name, the one the call's file imports
//!   under the written name, or declares, through a re-export, `import
//!   type`, a namespace import, an alias, a default import and `require`, a
//!   typed local's, a parameter's and a `this.<field>`'s alike, and the
//!   supertype walk from the class the import names
//!   (`ts-imported-type-receivers.test.ts`, `10e316d9` #2641; its `b860b214`
//!   half is `ts_imported_value_types` in `main.rs`);
//! - a local or parameter annotated as an array of a class calls an array's
//!   method on the array, so no project method, and any other method on an
//!   element, of the class; one annotated as a type's property
//!   (`Widget['inputEditor']`) has the property's declared type
//!   (`ts-array-annotated-receivers.test.ts`, `fb213d0b` #2639, `34b17f6b`
//!   #2640, `449eefa7`);
//! - a JS/TS method name may hold `$` (`ts-dollar-method-calls.test.ts`,
//!   `0d33925a` #2662);
//! - a call on an element of a class field (`this.items[0].save()`) is on
//!   the element type the field's declaration writes
//!   (`ts-this-field-element.test.ts`, `449eefa7`), and one on `new C()` is
//!   on `C` (`new-expression-receiver.test.ts`, `0d46dba0`; the two commits'
//!   cases of `expression-receiver-calls.test.ts`).
//!
//! Each upstream file is one fixture project here, its separate projects
//! put in their own directories. Rust edges carry no `refName`, so a call is
//! picked by the function or method it is made in, or by its line.

use super::support::{EdgeRow, Graph, NodeRow, Project};

const APP: &str = "{\"name\":\"app\"}";

/// The one function or method of `file` whose qualified name is `qualified`.
#[track_caller]
fn caller<'g>(graph: &'g Graph, file: &str, qualified: &str) -> &'g NodeRow {
    let found: Vec<&NodeRow> = graph
        .nodes
        .iter()
        .filter(|node| {
            node.file_path == file
                && node.qualified_name == qualified
                && matches!(node.kind.as_str(), "function" | "method")
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "one `{qualified}` in {file}: {found:?}\n{}",
        graph.report()
    );
    found[0]
}

fn target_label(graph: &Graph, edge: &EdgeRow) -> Option<String> {
    graph
        .node(&edge.target)
        .map(|target| format!("{}::{}", target.file_path, target.qualified_name))
}

/// `<target file>::<target qualified name>` of every `calls` edge out of the
/// function or method `qualified` of `file`, sorted.
#[track_caller]
fn callees(graph: &Graph, file: &str, qualified: &str) -> Vec<String> {
    let from = caller(graph, file, qualified);
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.source == from.id && edge.kind == "calls")
        .filter_map(|edge| target_label(graph, edge))
        .collect();
    out.sort();
    out
}

/// [`callees`] as a set: each target once.
#[track_caller]
fn distinct_callees(graph: &Graph, file: &str, qualified: &str) -> Vec<String> {
    let mut out = callees(graph, file, qualified);
    out.dedup();
    out
}

/// `<target file>::<target qualified name>` of every `calls` edge made on
/// line `line` of `file`, sorted.
fn calls_at(graph: &Graph, file: &str, line: i64) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && edge.line == Some(line))
        .filter(|edge| {
            graph
                .node(&edge.source)
                .is_some_and(|source| source.file_path == file)
        })
        .filter_map(|edge| target_label(graph, edge))
        .collect();
    out.sort();
    out
}

/// Qualified names of every `calls` edge into the method `qualified` of
/// `file`'s callers, sorted.
fn callers(graph: &Graph, file: &str, qualified: &str) -> Vec<String> {
    let into: Vec<&NodeRow> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == file && node.qualified_name == qualified)
        .collect();
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && into.iter().any(|node| node.id == edge.target))
        .filter_map(|edge| graph.node(&edge.source))
        .map(|source| source.qualified_name.clone())
        .collect();
    out.sort();
    out
}

fn labels(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

const STORE_ONE: &str = "export class Base {\n  reset() { return 1; }\n}\nexport class Store extends Base {\n  add(v: number) { return v; }\n}\n";
const STORE_TWO: &str = "export class Base {\n  reset() { return 2; }\n}\nexport class Store extends Base {\n  add(v: number) { return -v; }\n}\n";
const STORE_BARREL: &str = "export { Store } from './store';\n";

/// Upstream's `STORES` under `dir`: two classes named `Store`, each with the
/// same methods.
fn with_stores(project: Project, dir: &str) -> Project {
    project
        .file(&format!("{dir}/src/one/store.ts"), STORE_ONE)
        .file(&format!("{dir}/src/two/store.ts"), STORE_TWO)
        .file(&format!("{dir}/src/two/index.ts"), STORE_BARREL)
}

/// `ts-imported-type-receivers.test.ts`'s `10e316d9` cases, each `it` in a
/// directory of its own, but the one that reads a field off a namesake class
/// ([`upstream_2641_a_field_read_off_a_namesake_class_follows_the_calls_file`]).
fn imported_type_project() -> super::support::Indexed {
    let mut project = Project::new().file("package.json", APP);
    for dir in ["c1", "c2", "c3", "c4", "c7"] {
        project = with_stores(project, dir);
    }
    project
        .file(
            "c1/src/use-one.ts",
            "import { Store } from './one/store';\nexport function a(s: Store) {\n  return s.add(1);\n}\n",
        )
        .file(
            "c1/src/use-two.ts",
            "import { Store } from './two/store';\nexport function b(s: Store) {\n  return s.add(2);\n}\n",
        )
        .file(
            "c2/src/use-barrel.ts",
            "import { Store } from './two';\nexport function b(s: Store) {\n  return s.add(2);\n}\n",
        )
        .file(
            "c2/src/use-type.ts",
            "import type { Store } from './two/store';\nexport function t(s: Store) {\n  return s.add(3);\n}\n",
        )
        .file(
            "c2/src/use-ns.ts",
            "import * as two from './two/store';\nexport function n() {\n  const s = new two.Store();\n  return s.add(4);\n}\n",
        )
        .file(
            "c3/src/use-two.ts",
            "import { Store } from './two/store';\nexport function b(s: Store) {\n  return s.reset();\n}\n",
        )
        .file(
            "c4/src/user.ts",
            "import { Store } from './two/store';\nexport class User {\n  constructor(private readonly store: Store) {}\n  run() {\n    return this.store.add(3);\n  }\n}\n",
        )
        .file("c6/lib/one/store.js", "export class Store {\n  add(v) { return v; }\n}\n")
        .file("c6/lib/two/store.js", "export class Store {\n  add(v) { return -v; }\n}\n")
        .file(
            "c6/lib/use-new.js",
            "import { Store } from './two/store';\nexport function n() {\n  const s = new Store();\n  return s.add(5);\n}\n",
        )
        .file(
            "c6/lib/use-require.js",
            "const { Store } = require('./two/store');\nfunction r() {\n  const s = new Store();\n  return s.add(6);\n}\nmodule.exports = { r };\n",
        )
        .file(
            "c7/src/own.ts",
            "class Store {\n  add(v: number) { return v * 2; }\n}\nexport function o(s: Store) {\n  return s.add(7);\n}\n",
        )
        .index()
}

/// Upstream `ts-imported-type-receivers.test.ts` 59-74, 76-94, 96-104,
/// 106-120, 143-162 and 164-172: a typed parameter, a barrel's re-export,
/// `import type`, a namespace import's `new`, the base beside the imported
/// class, a `this.<field>`, JavaScript's `new` of an imported or required
/// class, and a class the call's own file declares.
#[test]
fn upstream_2641_a_typed_call_links_the_method_of_the_class_the_file_imports() {
    let project = imported_type_project();
    let graph = project.graph();
    assert_eq!(
        callees(graph, "c1/src/use-one.ts", "a"),
        labels(&["c1/src/one/store.ts::Store::add"]),
        "{}",
        graph.report()
    );
    assert_eq!(
        callees(graph, "c1/src/use-two.ts", "b"),
        labels(&["c1/src/two/store.ts::Store::add"])
    );
    assert_eq!(
        callees(graph, "c2/src/use-barrel.ts", "b"),
        labels(&["c2/src/two/store.ts::Store::add"])
    );
    assert_eq!(
        callees(graph, "c2/src/use-type.ts", "t"),
        labels(&["c2/src/two/store.ts::Store::add"])
    );
    assert_eq!(
        callees(graph, "c2/src/use-ns.ts", "n"),
        labels(&["c2/src/two/store.ts::Store::add"])
    );
    assert_eq!(
        callees(graph, "c3/src/use-two.ts", "b"),
        labels(&["c3/src/two/store.ts::Base::reset"])
    );
    assert_eq!(
        callees(graph, "c4/src/user.ts", "User::run"),
        labels(&["c4/src/two/store.ts::Store::add"])
    );
    assert_eq!(
        callees(graph, "c6/lib/use-new.js", "n"),
        labels(&["c6/lib/two/store.js::Store::add"])
    );
    assert_eq!(
        callees(graph, "c6/lib/use-require.js", "r"),
        labels(&["c6/lib/two/store.js::Store::add"])
    );
    assert_eq!(
        callees(graph, "c7/src/own.ts", "o"),
        labels(&["c7/src/own.ts::Store::add"])
    );
}

/// Upstream `ts-imported-type-receivers.test.ts` 122-141: the field of a
/// class whose own declaration isn't read is read off a same-named class
/// elsewhere, and its type is the class the call's own file imports.
#[test]
#[ignore = "B-TS4: a this-field read off a namesake class (b210e0eb #2645)"]
fn upstream_2641_a_field_read_off_a_namesake_class_follows_the_calls_file() {
    let project = with_stores(Project::new().file("package.json", APP), "c5")
        .file(
            "c5/src/app/mock.ts",
            "import { Store } from '../two/store';\nconst wrap = <T>(value: T) => value;\nexport class Mock {\n  private readonly store = wrap(new Store());\n  run() {\n    return this.store.add(1);\n  }\n}\n",
        )
        .file(
            "c5/src/other/mock.ts",
            "import { Store } from '../one/store';\nexport class Mock {\n  private readonly store = new Store();\n  run() {\n    return this.store.add(2);\n  }\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        callees(graph, "c5/src/app/mock.ts", "Mock::run"),
        labels(&["c5/src/two/store.ts::Store::add"]),
        "{}",
        graph.report()
    );
    assert_eq!(
        callees(graph, "c5/src/other/mock.ts", "Mock::run"),
        labels(&["c5/src/one/store.ts::Store::add"])
    );
}

/// Upstream `ts-array-annotated-receivers.test.ts`'s `CLASSES` under `dir`.
fn with_classes(project: Project, dir: &str, stack: &str) -> Project {
    project
        .file(
            &format!("{dir}/src/item.ts"),
            "export class Item {\n  find(key: string) { return key; }\n  push(value: number) { return value; }\n  flush() { return 0; }\n}\nexport class Repository<T> {\n  save(value: T) { return value; }\n  find(id: string) { return id; }\n}\n",
        )
        .file(&format!("{dir}/src/stack.ts"), stack)
}

const STACK: &str = "export class Stack {\n  findLast() { return 1; }\n}\n";
const STACK_FLUSH: &str =
    "export class Stack {\n  findLast() { return 1; }\n  flush() { return 2; }\n}\n";

/// Upstream `ts-array-annotated-receivers.test.ts`, each `it` in a
/// directory of its own (`a*` the arrays, `p*` the indexed types).
fn array_annotated_project() -> super::support::Indexed {
    let mut project = Project::new().file("package.json", APP);
    for dir in [
        "a1", "a2", "a3", "a4", "a5", "p1", "p2", "p3", "p4", "p5", "p6", "p7", "p9", "p10",
    ] {
        project = with_classes(project, dir, STACK);
    }
    project = with_classes(project, "p8", STACK_FLUSH);
    project
        .file(
            "a1/src/use.ts",
            "import { Item } from './item';\nexport function first(items: Item[]) {\n  return items.find((i) => i !== undefined);\n}\nexport function fill() {\n  const list: Item[] = [];\n  list.push(new Item());\n  return list;\n}\nexport function spaced(all: Item [], grid: Item[][]) {\n  all.find((i) => i !== undefined);\n  return grid.push([]);\n}\n",
        )
        .file(
            "a2/src/use.ts",
            "import { Item } from './item';\nexport function last(all: Item[]) {\n  return all.findLast((i) => i !== undefined);\n}\n",
        )
        .file(
            "a3/src/use.ts",
            "import { Repository } from './item';\nexport function saveAll(repos: Repository<string>[], value: string) {\n  repos.forEach((r) => r.save(value));\n  return repos.find((r) => r !== undefined);\n}\n",
        )
        .file(
            "a4/src/use.ts",
            "import { Item } from './item';\nexport function flushAll(d: Item[]) {\n  d.forEach((d) => d.flush());\n}\n",
        )
        .file(
            "a5/src/use.ts",
            "import { Item, Repository } from './item';\nexport function one(item: Item, repo: Repository<string>) {\n  repo.find('x');\n  return item.find('k');\n}\n",
        )
        .file(
            "p1/src/widget.ts",
            "export class CodeEditor {\n  executeEdits() { return true; }\n}\nexport interface Widget {\n  readonly inputEditor: CodeEditor;\n}\nexport class DiffEditor {\n  executeEdits() { return false; }\n}\n",
        )
        .file(
            "p1/src/use.ts",
            "import { Widget } from './widget';\nexport function edit(ed: Widget['inputEditor']) {\n  return ed.executeEdits();\n}\n",
        )
        .file(
            "p2/src/service.ts",
            "export class Visibility {\n  isVisible() { return true; }\n}\nexport class VisibilityService {\n  readonly pullRequests: Visibility = new Visibility();\n  isVisible() { return false; }\n}\n",
        )
        .file(
            "p2/src/use.ts",
            "import { VisibilityService } from './service';\nexport function shown(visibility: VisibilityService['pullRequests']) {\n  return visibility.isVisible();\n}\n",
        )
        .file(
            "p3/src/service.ts",
            "export interface Filter {\n  showAll(): boolean;\n}\nexport class VisibilityService {\n  readonly pullRequests!: Filter & { isVisible(): boolean };\n  isVisible() { return false; }\n}\n",
        )
        .file(
            "p3/src/use.ts",
            "import { VisibilityService } from './service';\nexport function shown(visibility: VisibilityService['pullRequests']) {\n  return visibility.isVisible();\n}\n",
        )
        .file(
            "p4/src/element.ts",
            "export class Element {\n  groupIds: string[] = [];\n  filter() { return this; }\n}\n",
        )
        .file(
            "p4/src/use.ts",
            "import { Element } from './element';\nexport function without(groupIds: Element['groupIds'], id: string) {\n  return groupIds.filter((g) => g !== id);\n}\n",
        )
        .file(
            "p5/src/one/editor.ts",
            "export class CodeEditor {\n  executeEdits() { return 1; }\n}\n",
        )
        .file(
            "p5/src/two/editor.ts",
            "export class CodeEditor {\n  executeEdits() { return 2; }\n}\n",
        )
        .file(
            "p5/src/widget-one.ts",
            "import { CodeEditor } from './one/editor';\nexport interface WidgetOne {\n  readonly inputEditor: CodeEditor;\n}\n",
        )
        .file(
            "p5/src/widget-two.ts",
            "import { CodeEditor } from './two/editor';\nexport interface WidgetTwo {\n  readonly inputEditor: CodeEditor;\n}\n",
        )
        .file(
            "p5/src/use-one.ts",
            "import { WidgetOne } from './widget-one';\nexport function edit(ed: WidgetOne['inputEditor']) {\n  return ed.executeEdits();\n}\n",
        )
        .file(
            "p5/src/use-two.ts",
            "import { WidgetTwo } from './widget-two';\nexport function edit(ed: WidgetTwo['inputEditor']) {\n  return ed.executeEdits();\n}\n",
        )
        .file(
            "p6/src/a/widget.ts",
            "export class CodeEditor {\n  executeEdits() { return 1; }\n}\nexport interface Widget {\n  readonly inputEditor: CodeEditor;\n}\n",
        )
        .file(
            "p6/src/b/widget.ts",
            "export class CodeEditor {\n  executeEdits() { return 2; }\n}\nexport interface Widget {\n  readonly inputEditor: CodeEditor;\n}\n",
        )
        .file(
            "p6/src/use-a.ts",
            "import { Widget } from './a/widget';\nexport function edit(ed: Widget['inputEditor']) {\n  return ed.executeEdits();\n}\n",
        )
        .file(
            "p6/src/use-b.ts",
            "import type { Widget } from './b/widget';\nexport function edit(ed: Widget['inputEditor']) {\n  return ed.executeEdits();\n}\n",
        )
        .file(
            "p7/src/emitter.ts",
            "export class Emitter<T> {\n  get event() { return (listener: (e: T) => void) => listener; }\n  fire(event: T) { return event; }\n}\n",
        )
        .file(
            "p7/src/use.test.ts",
            "import { Emitter } from './emitter';\ndeclare function suite(name: string, body: () => void): void;\nsuite('pty', () => {\n  let onDone: Emitter<number>;\n  let pty: {\n    onDone: Emitter<number>['event'];\n  };\n  suite('fires', () => {\n    onDone.fire(1);\n  });\n});\n",
        )
        .file(
            "p8/src/state.ts",
            "export type State<Item = unknown> = { current: Item };\nexport class Shaped<Item extends { id: string } = any> { current!: Item; }\n",
        )
        .file(
            "p8/src/use.ts",
            "import { State, Shaped } from './state';\nexport function viaAlias(x: State['current']) { return x.flush(); }\nexport function viaShaped(x: Shaped['current']) { return x.flush(); }\n",
        )
        .file(
            "p10/src/holder.ts",
            "import { Item } from './item';\nexport class Holder {\n  items: Item[] = [];\n}\n",
        )
        .file(
            "p10/src/use.ts",
            "import { Holder } from './holder';\nexport function pick(items: Holder['items']) {\n  items.find((i) => i !== undefined);\n  return items.flush();\n}\n",
        )
        .file(
            "p9/src/logger.ts",
            "export class Logger {\n  info(message: string) { return message; }\n}\n",
        )
        .file(
            "p9/src/use.ts",
            "import { Logger } from './logger';\nfunction make(logger: Logger) { return logger; }\nexport function log(logger: Parameters<typeof make>[0]) {\n  return logger.info('x');\n}\n",
        )
        .index()
}

/// Upstream `ts-array-annotated-receivers.test.ts` 70-139: an array's own
/// method on a local or parameter annotated as an array of a class links to
/// nothing, nor to another class's method by its name; any other method is
/// an element's, of the class.
#[test]
fn upstream_2639_an_array_method_on_an_array_of_a_class_links_nothing() {
    let project = array_annotated_project();
    let graph = project.graph();
    for function in ["first", "fill", "spaced"] {
        assert_eq!(
            callees(graph, "a1/src/use.ts", function),
            Vec::<String>::new(),
            "{function}\n{}",
            graph.report()
        );
    }
    assert_eq!(
        callees(graph, "a2/src/use.ts", "last"),
        Vec::<String>::new()
    );
    assert_eq!(calls_at(graph, "a3/src/use.ts", 4), Vec::<String>::new());
    assert!(
        !callees(graph, "a3/src/use.ts", "saveAll")
            .contains(&"a3/src/item.ts::Repository::find".to_string())
    );
    assert_eq!(
        callees(graph, "a4/src/use.ts", "flushAll"),
        labels(&["a4/src/item.ts::Item::flush"])
    );
    assert_eq!(
        callees(graph, "a5/src/use.ts", "one"),
        labels(&[
            "a5/src/item.ts::Item::find",
            "a5/src/item.ts::Repository::find"
        ])
    );
}

/// Upstream `ts-array-annotated-receivers.test.ts` 141-305: a local
/// annotated as a type's property has the property's declared type, read
/// off the indexed type the call's file imports, its class the one the
/// declaring file imports or declares; an array property follows the array
/// rules; a property typed by a type parameter, or one whose type isn't
/// written there, reads as before.
#[test]
fn upstream_2640_an_indexed_type_has_its_propertys_declared_type() {
    let project = array_annotated_project();
    let graph = project.graph();
    assert_eq!(
        callees(graph, "p1/src/use.ts", "edit"),
        labels(&["p1/src/widget.ts::CodeEditor::executeEdits"]),
        "{}",
        graph.report()
    );
    assert_eq!(
        callees(graph, "p2/src/use.ts", "shown"),
        labels(&["p2/src/service.ts::Visibility::isVisible"])
    );
    assert_eq!(
        callees(graph, "p3/src/use.ts", "shown"),
        Vec::<String>::new()
    );
    assert_eq!(
        callees(graph, "p4/src/use.ts", "without"),
        Vec::<String>::new()
    );
    assert_eq!(
        callees(graph, "p5/src/use-one.ts", "edit"),
        labels(&["p5/src/one/editor.ts::CodeEditor::executeEdits"])
    );
    assert_eq!(
        callees(graph, "p5/src/use-two.ts", "edit"),
        labels(&["p5/src/two/editor.ts::CodeEditor::executeEdits"])
    );
    assert_eq!(
        callees(graph, "p6/src/use-a.ts", "edit"),
        labels(&["p6/src/a/widget.ts::CodeEditor::executeEdits"])
    );
    assert_eq!(
        callees(graph, "p6/src/use-b.ts", "edit"),
        labels(&["p6/src/b/widget.ts::CodeEditor::executeEdits"])
    );
    assert_eq!(
        calls_at(graph, "p7/src/use.test.ts", 9),
        labels(&["p7/src/emitter.ts::Emitter::fire"])
    );
    assert_eq!(
        callees(graph, "p8/src/use.ts", "viaAlias"),
        Vec::<String>::new()
    );
    assert_eq!(
        callees(graph, "p8/src/use.ts", "viaShaped"),
        Vec::<String>::new()
    );
    assert_eq!(callees(graph, "p9/src/use.ts", "log"), Vec::<String>::new());
    // An array property of a class: an array's own method links nothing, any
    // other is an element's.
    assert_eq!(
        callees(graph, "p10/src/use.ts", "pick"),
        labels(&["p10/src/item.ts::Item::flush"])
    );
}

/// Upstream `ts-dollar-method-calls.test.ts` 31-48, 50-62 and 99-109: a
/// method whose name has a `$` is reached through a field's or a
/// parameter's type, an RPC proxy's interface included, and not when the
/// type lacks it.
#[test]
fn upstream_2662_a_dollar_method_resolves_through_its_receivers_type() {
    let project = Project::new()
        .file("package.json", APP)
        .file(
            "d1/src/common/organization.service.ts",
            "export abstract class OrganizationService {\n  abstract organizations$(userId: string): string[];\n}\n",
        )
        .file(
            "d1/src/legacy/organization.service.ts",
            "export class OrganizationService {\n  organizations$(userId: string) {\n    return [userId];\n  }\n}\n",
        )
        .file(
            "d1/src/app/vault.component.ts",
            "import { OrganizationService } from '../common/organization.service';\nexport class VaultComponent {\n  constructor(private readonly organizationService: OrganizationService) {}\n  load() {\n    return this.organizationService.organizations$('u');\n  }\n}\nexport function load(service: OrganizationService) {\n  return service.organizations$('u');\n}\n",
        )
        .file(
            "d2/src/api/extHost.protocol.ts",
            "export interface MainThreadDocumentsShape {\n  $acceptModelChanged(uri: string): void;\n}\n",
        )
        .file(
            "d2/src/api/extHostDocuments.ts",
            "import { MainThreadDocumentsShape } from './extHost.protocol';\nexport class ExtHostDocuments {\n  constructor(private readonly _proxy: MainThreadDocumentsShape) {}\n  change() {\n    this._proxy.$acceptModelChanged('a');\n  }\n}\n",
        )
        .file(
            "d4/src/state/store.ts",
            "export class Store {\n  get(key: string) {\n    return key;\n  }\n}\n",
        )
        .file(
            "d4/src/state/other.ts",
            "export class Other {\n  state$() {\n    return 1;\n  }\n}\n",
        )
        .file(
            "d4/src/app/view.ts",
            "import { Store } from '../state/store';\nexport class View {\n  private readonly store = new Store();\n  run() {\n    return this.store.state$();\n  }\n}\n",
        )
        .index();
    let graph = project.graph();
    let organizations =
        "d1/src/common/organization.service.ts::OrganizationService::organizations$";
    assert_eq!(
        callees(
            graph,
            "d1/src/app/vault.component.ts",
            "VaultComponent::load"
        ),
        labels(&[organizations]),
        "{}",
        graph.report()
    );
    assert_eq!(
        callees(graph, "d1/src/app/vault.component.ts", "load"),
        labels(&[organizations])
    );
    assert_eq!(
        callees(
            graph,
            "d2/src/api/extHostDocuments.ts",
            "ExtHostDocuments::change"
        ),
        labels(&["d2/src/api/extHost.protocol.ts::MainThreadDocumentsShape::$acceptModelChanged"])
    );
    assert_eq!(
        callees(graph, "d4/src/app/view.ts", "View::run"),
        Vec::<String>::new()
    );
}

/// Upstream `ts-dollar-method-calls.test.ts` 64-97: a sync that adds the
/// class after the caller links the call.
#[test]
fn upstream_2662_a_dollar_method_is_linked_by_a_sync_that_adds_the_class() {
    let mut project = Project::new()
        .file("package.json", APP)
        .file(
            "src/app/vault.component.ts",
            "import { OrganizationService } from '../common/organization.service';\nexport function load(service: OrganizationService) {\n  return service.organizations$('u');\n}\n",
        )
        .index();
    assert_eq!(
        callees(project.graph(), "src/app/vault.component.ts", "load"),
        Vec::<String>::new()
    );
    project.write(
        "src/common/organization.service.ts",
        "export abstract class OrganizationService {\n  abstract organizations$(userId: string): string[];\n}\n",
    );
    let graph = project.sync();
    assert_eq!(
        callees(graph, "src/app/vault.component.ts", "load"),
        labels(&["src/common/organization.service.ts::OrganizationService::organizations$"]),
        "{}",
        graph.report()
    );
}

/// Upstream `ts-this-field-element.test.ts`: a call on an element of a
/// this-field reaches the element type its declaration writes (`X[]`,
/// `Array<X>`, `Record<K, X>`), through a cast, `!` and a private field;
/// `this['svc']` is the field; a built-in element, a class's own type
/// parameter, a union with another type or an intersection reach nothing.
#[test]
fn upstream_449eefa7_a_call_on_a_this_field_element_reaches_the_element_type() {
    let project = Project::new()
        .file(
            "src/model.ts",
            "export class Item { save() { return 1; } }\nexport class Handler { handle(t: string) { return t; } start() { return 0; } }\n",
        )
        .file(
            "src/decoy.ts",
            "export class UndoStack { push(entry: string) { return entry; } }\nexport class Other { save() { return 2; } handle(t: string) { return t; } }\n",
        )
        .file(
            "src/holder.ts",
            "import { Item, Handler } from './model';\nexport class Holder {\n  private items: Item[] = [];\n  private list: Array<Item> = [];\n  private handlers: Record<string, Handler> = {};\n  private listeners: Record<string, string[]> = {};\n  private names: string[] = [];\n  private svc: Handler = new Handler();\n  #store: Item[] = [];\n  first() { return this.items[0].save(); }\n  fromList(i: number) { return this.list[i].save(); }\n  fire(t: string) { return this.handlers[t].handle(t); }\n  keyed() { return this.handlers[\"main\"].handle(\"x\"); }\n  cast() { return (this.items[1] as Item).save(); }\n  asserted() { return this.items![0]!.save(); }\n  privately() { return this.#store[0].save(); }\n  byKey() { return this['svc'].start(); }\n  on(type: string, h: string) { this.listeners[type].push(h); }\n  builtin(i: number) { return this.names[i].trim(); }\n}\n",
        )
        .file(
            "src/store.ts",
            "export class Store<Item> {\n  private items: Item[] = [];\n  private byKey: Record<string, Item> = {};\n  first() { return this.items[0].save(); }\n  keyed(k: string) { return this.byKey[k].save(); }\n}\nexport class Wide<\n  A,\n  B,\n  Item\n> {\n  private items: Item[] = [];\n  first() { return this.items[0].save(); }\n}\nexport class Shaped<Item extends { id: string }> {\n  private items: Item[] = [];\n  first() { return this.items[0].save(); }\n}\n",
        )
        .file(
            "src/mixed.ts",
            "import { Item } from './model';\nimport { Other } from './decoy';\nexport class Mixed {\n  private entries: Item[] | Other[] = [];\n  private maybe: Item[] | null = null;\n  either() { return this.entries[0].save(); }\n  nullable() { return this.maybe![0].save(); }\n  private below: Array<Item>\n    | Other = [];\n  private joined: Item[] & Other[] = [];\n  continued() { return this.below[0].save(); }\n  both() { return this.joined[0].save(); }\n}\n",
        )
        .index();
    let graph = project.graph();
    for (method, target) in [
        ("first", "src/model.ts::Item::save"),
        ("fromList", "src/model.ts::Item::save"),
        ("fire", "src/model.ts::Handler::handle"),
        ("keyed", "src/model.ts::Handler::handle"),
        ("cast", "src/model.ts::Item::save"),
        ("asserted", "src/model.ts::Item::save"),
        ("privately", "src/model.ts::Item::save"),
        ("byKey", "src/model.ts::Handler::start"),
    ] {
        assert_eq!(
            callees(graph, "src/holder.ts", &format!("Holder::{method}")),
            labels(&[target]),
            "{method}\n{}",
            graph.report()
        );
    }
    for method in ["on", "builtin"] {
        assert_eq!(
            callees(graph, "src/holder.ts", &format!("Holder::{method}")),
            Vec::<String>::new(),
            "{method}"
        );
    }
    for qualified in [
        "Store::first",
        "Store::keyed",
        "Wide::first",
        "Shaped::first",
    ] {
        assert_eq!(
            callees(graph, "src/store.ts", qualified),
            Vec::<String>::new(),
            "{qualified}"
        );
    }
    for (method, expected) in [
        ("either", vec![]),
        ("nullable", labels(&["src/model.ts::Item::save"])),
        ("continued", vec![]),
        ("both", vec![]),
    ] {
        assert_eq!(
            callees(graph, "src/mixed.ts", &format!("Mixed::{method}")),
            expected,
            "{method}"
        );
    }
}

/// Upstream `new-expression-receiver.test.ts` 60-74 and 76-112: a built-in
/// or external constructed class binds no project method; a project class
/// resolves its own and inherited methods, through an alias and a namespace
/// too; JavaScript the same; of two classes sharing a name, the one the
/// file imports is the one constructed.
#[test]
fn upstream_0d46dba0_a_call_on_new_c_resolves_through_c() {
    let project = Project::new()
        .file(
            "n1/src/db.ts",
            "export class SqliteDatabase { exec(sql: string) { return sql; } get(k: string) { return k; } }\nexport class Printer { toString() { return \"p\"; } }\n",
        )
        .file(
            "n1/src/runner.ts",
            "export class Base { baseMethod() { return 1; } }\nexport class Runner { run() { return 1; } }\nexport class Sub extends Base { own() { return 2; } }\n",
        )
        .file(
            "n1/src/use.ts",
            "import { Runner, Sub, Runner as R } from './runner';\nimport * as rr from './runner';\nexport function builtins(p: string, u: string, s: string) {\n  const a = new RegExp(p).exec(s);\n  const b = new URL(u).toString();\n  const c = new Map([[1, 2]]).get(1);\n  const d = new Date().getTime();\n  return [a, b, c, d];\n}\nexport function projectClasses() {\n  return new Runner().run() + new Sub().baseMethod() + new Sub().own() + new R().run() + new rr.Runner().run();\n}\n",
        )
        .file(
            "n1/src/plain.js",
            "const { Runner } = require('./runner');\nfunction jsCalls(p, s) {\n  new RegExp(p).exec(s);\n  new Set([1]).get(1);\n  return new Runner().run();\n}\nmodule.exports = { jsCalls };\n",
        )
        .file("n2/src/a/runner.ts", "export class Runner { run() { return 1; } }\n")
        .file("n2/src/b/runner.ts", "export class Runner { run() { return 2; } }\n")
        .file(
            "n2/src/aa/use-a.ts",
            "import { Runner } from '../a/runner';\nexport function useA() { return new Runner().run(); }\n",
        )
        .file(
            "n2/src/zz/use-b.ts",
            "import { Runner as Job } from '../b/runner';\nexport function useB() { return new Job().run(); }\n",
        )
        .file(
            "n4/src/params.js",
            "function Params() {}\nParams.prototype.render = function render() { return 1; };\nmodule.exports = { Params };\n",
        )
        .file("n4/src/other.js", "export class Other { render() { return 2; } }\n")
        .file(
            "n4/src/use.js",
            "const { Params } = require('./params');\nfunction use() { return new Params().render(); }\nmodule.exports = { use };\n",
        )
        .file(
            "n3/src/box.js",
            "export class Box {\n  copy(other) { return this; }\n  init() { return this; }\n  clone() { return new this.constructor().copy(this); }\n  static create() { return new this().init(); }\n}\n",
        )
        .file(
            "n3/src/other.js",
            "export class Other {\n  copy(o) { return o; }\n  init() { return 1; }\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        callees(graph, "n1/src/use.ts", "builtins"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
    for method in [
        "SqliteDatabase::exec",
        "SqliteDatabase::get",
        "Printer::toString",
    ] {
        assert_eq!(
            callers(graph, "n1/src/db.ts", method),
            Vec::<String>::new(),
            "{method}"
        );
    }
    assert_eq!(
        distinct_callees(graph, "n1/src/use.ts", "projectClasses"),
        labels(&[
            "n1/src/runner.ts::Base::baseMethod",
            "n1/src/runner.ts::Runner::run",
            "n1/src/runner.ts::Sub::own",
        ])
    );
    assert_eq!(
        callees(graph, "n1/src/plain.js", "jsCalls"),
        labels(&["n1/src/runner.ts::Runner::run"])
    );
    assert_eq!(
        callees(graph, "n2/src/aa/use-a.ts", "useA"),
        labels(&["n2/src/a/runner.ts::Runner::run"])
    );
    assert_eq!(
        callees(graph, "n2/src/zz/use-b.ts", "useB"),
        labels(&["n2/src/b/runner.ts::Runner::run"])
    );
    // An ES5 constructor function keeps the method assigned onto its
    // prototype (upstream `matchNewReceiverCall`).
    assert_eq!(
        callees(graph, "n4/src/use.js", "use"),
        labels(&["n4/src/params.js::render"])
    );
    // `new this.constructor().copy(this)` and a static `new this().init()`
    // keep the bare name, as a call on `this` does (upstream 114-145).
    assert_eq!(
        callees(graph, "n3/src/box.js", "Box::clone"),
        labels(&["n3/src/box.js::Box::copy"])
    );
    assert_eq!(
        callees(graph, "n3/src/box.js", "Box::create"),
        labels(&["n3/src/box.js::Box::init"])
    );
}

/// Upstream `expression-receiver-calls.test.ts` 92-94 (`449eefa7`): a
/// method on an element of a field does not bind by its bare name, here
/// to an interface's function-typed property of the name.
#[test]
fn upstream_449eefa7_an_element_of_a_field_does_not_bind_by_its_bare_name() {
    let project = Project::new()
        .file(
            "src/stack.ts",
            "export interface UndoStack { push: (entry: string) => void; }\n",
        )
        .file(
            "src/bus.ts",
            "export class Bus {\n  private listeners: Record<string, string[]> = {};\n  on(type: string, handler: string) { this.listeners[type].push(handler); }\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        callees(graph, "src/bus.ts", "Bus::on"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
}

/// The `c55efeef` probes (`$E2/B/research/f10f14-probes/probes/`): N 121's
/// c6, G24's namespace `new`, B 28, B 30 and B 40.
#[test]
fn c55efeef_typed_receiver_probes() {
    let project = Project::new()
        .file("package.json", "{\"name\":\"app\",\"version\":\"1.0.0\"}")
        .file("c6/src/a.ts", "export class Widget { run() { return 1 } }\n")
        .file("c6/src/b.ts", "export class Widget { run() { return 2 } }\n")
        .file(
            "c6/src/use.ts",
            "import { Widget } from './b'\nexport function go() {\n  const w = new Widget()\n  return w.run()\n}\n",
        )
        .file(
            "g24/src/lib/index.ts",
            "export class LRUCache { get(k: number) { return k } }\n",
        )
        .file(
            "g24/src/use-namespace.ts",
            "import * as lib from './lib'\nexport function use() {\n  const cache = new lib.LRUCache()\n  return cache.get(1)\n}\n",
        )
        .file(
            "b28/src/arr.ts",
            "import { Item } from './item'\nexport function arr(items: Item[]) {\n  items.find(x => x)\n  items.map(x => x)\n  items.dispose()\n}\n",
        )
        .file(
            "b28/src/item.ts",
            "export class Item { find() { return 1 } map() { return 2 } dispose() { return 3 } }\n",
        )
        .file(
            "b30/src/idx.ts",
            "import { IChatWidget } from './w'\nexport function idx(editor: IChatWidget['inputEditor']) {\n  editor.focus()\n}\n",
        )
        .file(
            "b30/src/w.ts",
            "export class Editor { focus() { return 1 } }\nexport class IChatWidget { inputEditor!: Editor\n  focus() { return 2 } }\n",
        )
        .file(
            "b40/src/c.ts",
            "import { DataService } from './data'\nexport class C {\n  constructor(private plain: DataService) {}\n  go() { this.plain.organizations$('x'); this.plain.$accept(); return this.plain.load() }\n}\n",
        )
        .file(
            "b40/src/data.ts",
            "export class DataService { organizations$(id: string) { return id } $accept() { return 1 } load() { return 2 } }\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        callees(graph, "c6/src/use.ts", "go"),
        labels(&["c6/src/b.ts::Widget::run"]),
        "{}",
        graph.report()
    );
    assert_eq!(
        callees(graph, "g24/src/use-namespace.ts", "use"),
        labels(&["g24/src/lib/index.ts::LRUCache::get"])
    );
    assert_eq!(
        callees(graph, "b28/src/arr.ts", "arr"),
        labels(&["b28/src/item.ts::Item::dispose"])
    );
    assert_eq!(
        callees(graph, "b30/src/idx.ts", "idx"),
        labels(&["b30/src/w.ts::Editor::focus"])
    );
    assert_eq!(
        callees(graph, "b40/src/c.ts", "C::go"),
        labels(&[
            "b40/src/data.ts::DataService::$accept",
            "b40/src/data.ts::DataService::load",
            "b40/src/data.ts::DataService::organizations$",
        ])
    );
}

/// The base a typed call inherits through is the one the imported class's
/// own `extends` edge reaches, beside it or imported by its file, not a
/// same-named base found by the base's name.
#[test]
fn a_typed_call_inherits_through_the_imported_class_own_supertypes() {
    let store = "import { Base } from './base';\nexport class Store extends Base {\n  add(v: number) { return v; }\n}\n";
    let project = Project::new()
        .file("package.json", APP)
        .file("src/one/base.ts", "export class Base {\n  reset() { return 1; }\n}\n")
        .file("src/one/store.ts", store)
        .file("src/two/base.ts", "export class Base {\n  reset() { return 2; }\n}\n")
        .file("src/two/store.ts", store)
        .file(
            "src/use-two.ts",
            "import { Store } from './two/store';\nexport function b(s: Store) {\n  return s.reset();\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        callees(graph, "src/use-two.ts", "b"),
        labels(&["src/two/base.ts::Base::reset"]),
        "{}",
        graph.report()
    );
}

/// The import's class whichever of two same-named classes it is, in both
/// directory orders (`a` before `b` and `b` before `a`); an alias, a default
/// import and a barrel's `{ default as X }` are typed by the class they
/// bind, under its own name (B 87's c1, B 90's n1); a type the file
/// neither imports nor declares, and an import that binds no class, type
/// nothing.
#[test]
fn a_typed_receiver_follows_the_import_binding_and_no_further() {
    let project = Project::new()
        .file("package.json", APP)
        .file("o1/src/a.ts", "export class Widget { run() { return 1; } }\n")
        .file("o1/src/b.ts", "export class Widget { run() { return 2; } }\n")
        .file(
            "o1/src/use-a.ts",
            "import { Widget } from './a';\nexport function viaA(w: Widget) { return w.run(); }\n",
        )
        .file(
            "o1/src/use-b.ts",
            "import { Widget } from './b';\nexport function viaB(w: Widget) { return w.run(); }\n",
        )
        .file(
            "o2/src/x.ts",
            "export class A { static create() { return 1; } run(): number { return 1; } }\nexport class B { static create() { return 1; } run(): number { return 1; } }\nexport default B;\n",
        )
        .file(
            "o2/src/t.ts",
            "import T from './x';\nexport function typed(v: T): number { return v.run(); }\n",
        )
        .file(
            "o2/src/alias.ts",
            "import { A as Named } from './x';\nexport function aliased(v: Named): number { return v.run(); }\n",
        )
        .file("o3/src/lib/impl.ts", "export default class Impl { run() { return 1; } }\n")
        .file(
            "o3/src/lib/index.ts",
            "export { default as Widget } from './impl';\n",
        )
        .file(
            "o3/src/other/widget.ts",
            "export class Widget { run() { return 2; } }\n",
        )
        .file(
            "o3/src/use.ts",
            "import { Widget } from './lib';\nexport function call(w: Widget) { return w.run(); }\n",
        )
        .file("o4/src/ghost.ts", "export class Ghost { run() { return 1; } }\n")
        .file(
            "o4/src/use.ts",
            "export function haunt(g: Ghost) { return g.run(); }\n",
        )
        .file(
            "o4/src/missing.ts",
            "import { Ghost as Spook } from './nowhere';\nexport function scare(g: Spook) { return g.run(); }\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        callees(graph, "o1/src/use-a.ts", "viaA"),
        labels(&["o1/src/a.ts::Widget::run"]),
        "{}",
        graph.report()
    );
    assert_eq!(
        callees(graph, "o1/src/use-b.ts", "viaB"),
        labels(&["o1/src/b.ts::Widget::run"])
    );
    assert_eq!(
        callees(graph, "o2/src/t.ts", "typed"),
        labels(&["o2/src/x.ts::B::run"])
    );
    assert_eq!(
        callees(graph, "o2/src/alias.ts", "aliased"),
        labels(&["o2/src/x.ts::A::run"])
    );
    assert_eq!(
        callees(graph, "o3/src/use.ts", "call"),
        labels(&["o3/src/lib/impl.ts::Impl::run"])
    );
    assert_eq!(
        callees(graph, "o4/src/use.ts", "haunt"),
        Vec::<String>::new()
    );
    assert_eq!(
        callees(graph, "o4/src/missing.ts", "scare"),
        Vec::<String>::new()
    );
}

/// G24 shape 1 through a namespace import: `new lib.C()`, a `lib.C`
/// annotation and parameter (X25's `53ad0d48` ns1-ns3 fixture); and a class
/// from a package, a built-in and an element of a built-in type reach no
/// project method.
#[test]
fn a_namespace_qualified_type_and_an_outside_class_type_as_written() {
    let project = Project::new()
        .file("package.json", "{\"name\":\"app\",\"dependencies\":{\"pkg\":\"1.0.0\"}}")
        .file(
            "src/lru-cache.ts",
            "export class LRUCache<K, V> {\n  constructor(private max: number) {}\n  get(key: K): V | undefined { return undefined; }\n  set(key: K, value: V) { return this; }\n}\n",
        )
        .file(
            "src/ns-annotated.ts",
            "import * as lib from './lru-cache';\nexport function h(make: () => lib.LRUCache<string, number>) {\n  const cache: lib.LRUCache<string, number> = make();\n  return cache.get('k');\n}\n",
        )
        .file(
            "src/ns-new.ts",
            "import * as lib from './lru-cache';\nexport function g() {\n  const cache = new lib.LRUCache<string, number>(3);\n  return cache.get('k');\n}\n",
        )
        .file(
            "src/ns-param.ts",
            "import * as lib from './lru-cache';\nexport function i(cache: lib.LRUCache<string, number>) {\n  return cache.get('k');\n}\n",
        )
        .file(
            "src/pkg-class.ts",
            "import { Client } from 'pkg';\nexport function fetchAll() { return new Client().get('k'); }\n",
        )
        .file(
            "src/local.ts",
            "export class Client { get(k: string) { return k; } }\nexport class Map { get(k: string) { return k; } }\n",
        )
        .file(
            "src/builtin.ts",
            "export function lookups(names: string[]) {\n  names.at(0);\n  return new Map<string, string>().get('k');\n}\n",
        )
        .index();
    let graph = project.graph();
    for (file, function) in [
        ("src/ns-annotated.ts", "h"),
        ("src/ns-new.ts", "g"),
        ("src/ns-param.ts", "i"),
    ] {
        assert!(
            callees(graph, file, function).contains(&"src/lru-cache.ts::LRUCache::get".to_string()),
            "{file}\n{}",
            graph.report()
        );
    }
    assert_eq!(
        callees(graph, "src/pkg-class.ts", "fetchAll"),
        Vec::<String>::new()
    );
    assert_eq!(
        callees(graph, "src/builtin.ts", "lookups"),
        Vec::<String>::new()
    );
}

/// A namespace's member as an annotation (`textChanges.ChangeTracker`)
/// types nothing when the import binds the member to no project
/// declaration (a module that does not export the namespace, a path that
/// finds no file, a package): the line is no declaration, and the call
/// keeps the link it had before such an annotation was read (the class
/// the receiver's name spells, as typescript's `services/` calls through
/// `_namespaces/ts.ts` do). A class field annotated that way gives a
/// receiver named after it no type either, bound or not.
#[test]
fn a_namespace_annotation_the_import_does_not_bind_types_nothing() {
    const CASES: [(&str, &str, &str); 3] = [
        ("g1", "./_namespaces/ts", "Change"),
        ("g2", "./nowhere", "Edit"),
        ("g3", "pkg", "Text"),
    ];
    let mut project = Project::new().file("package.json", APP);
    for (dir, from, word) in CASES {
        let lower = word.to_lowercase();
        project = project
            .file(
                &format!("{dir}/src/trackers.ts"),
                &format!("export class {word}Tracker {{\n  replaceNode(n: number) {{ return n; }}\n}}\n"),
            )
            .file(
                &format!("{dir}/src/fix.ts"),
                &format!("import {{ ns }} from '{from}';\nexport function fix(make: () => ns.{word}Tracker) {{\n  const {lower}Tracker: ns.{word}Tracker = make();\n  return {lower}Tracker.replaceNode(1);\n}}\n"),
            );
    }
    let project = project
        .file("g1/src/_namespaces/ts.ts", "export const version = 1;\n")
        .file(
            "g4/src/trackers.ts",
            "export class FieldTracker {\n  replaceNode(n: number) { return n; }\n}\n",
        )
        .file(
            "g4/src/holder.ts",
            "import { ns } from 'pkg';\nexport class Holder {\n  private fieldTracker: ns.FieldTracker;\n  peek(deps: any) {\n    const { fieldTracker } = deps;\n    return fieldTracker.replaceNode(1);\n  }\n}\n",
        )
        .index();
    let graph = project.graph();
    for (dir, _, word) in CASES {
        assert_eq!(
            callees(graph, &format!("{dir}/src/fix.ts"), "fix"),
            [format!("{dir}/src/trackers.ts::{word}Tracker::replaceNode")],
            "{dir}\n{}",
            graph.report()
        );
    }
    assert_eq!(
        callees(graph, "g4/src/holder.ts", "Holder::peek"),
        ["g4/src/trackers.ts::FieldTracker::replaceNode"],
        "{}",
        graph.report()
    );
}

/// A receiver typed as one of a type's properties (`Widget['inputEditor']`)
/// reads the import's answer for both types: an indexed type the call's file
/// neither imports nor declares (one project type of the name or two), one
/// it imports from a package, and a property whose type the declaring file
/// imports from a package type nothing, whatever project types share the
/// names (the rule a typed local's type follows, #1566); nor does an
/// imported indexed type whose declaration lacks the property, though
/// another type of the name declares it.
#[test]
fn an_indexed_type_the_call_cannot_see_types_nothing() {
    const EDITOR_A: &str = "export class EditorA {\n  focus() { return 1; }\n}\n";
    const WIDGET_A: &str =
        "import { EditorA } from '../ea';\nexport interface Widget {\n  inputEditor: EditorA;\n}\n";
    const USE: &str = "export function f(ed: Widget['inputEditor']) {\n  return ed.focus();\n}\n";
    let project = Project::new()
        .file("package.json", "{\"name\":\"app\",\"dependencies\":{\"pkg\":\"1.0.0\"}}")
        .file("i1/src/ea.ts", EDITOR_A)
        .file("i1/src/eb.ts", "export class EditorB {\n  focus() { return 2; }\n}\n")
        .file("i1/src/t1/types.ts", WIDGET_A)
        .file(
            "i1/src/t2/types.ts",
            "import { EditorB } from '../eb';\nexport interface Widget {\n  inputEditor: EditorB;\n}\n",
        )
        .file("i1/src/use.ts", USE)
        .file("i2/src/ea.ts", EDITOR_A)
        .file("i2/src/t1/types.ts", WIDGET_A)
        .file("i2/src/use.ts", USE)
        .file("i3/src/ea.ts", EDITOR_A)
        .file(
            "i3/src/types.ts",
            "import { EditorA } from './ea';\nexport interface Widget {\n  inputEditor: EditorA;\n}\n",
        )
        .file(
            "i3/src/use.ts",
            &format!("import {{ Widget }} from 'pkg';\n{USE}"),
        )
        .file("i4/src/ea.ts", "export class Editor {\n  focus() { return 1; }\n}\n")
        .file(
            "i4/src/types.ts",
            "import { Editor } from 'pkg';\nexport interface Widget {\n  inputEditor: Editor;\n}\n",
        )
        .file(
            "i4/src/use.ts",
            &format!("import {{ Widget }} from './types';\n{USE}"),
        )
        .file("i5/src/ea.ts", EDITOR_A)
        .file("i5/src/w1/types.ts", "export interface Widget {\n  other: number;\n}\n")
        .file(
            "i5/src/w2/types.ts",
            "import { EditorA } from '../ea';\nexport interface Widget {\n  inputEditor: EditorA;\n}\n",
        )
        .file(
            "i5/src/use.ts",
            &format!("import {{ Widget }} from './w1/types';\n{USE}"),
        )
        .index();
    let graph = project.graph();
    for dir in ["i1", "i2", "i3", "i4", "i5"] {
        assert_eq!(
            callees(graph, &format!("{dir}/src/use.ts"), "f"),
            Vec::<String>::new(),
            "{dir}\n{}",
            graph.report()
        );
    }
}

/// A receiver whose type this port reads through the import (a namespace's
/// class, an alias, a default import, an element of a field, a constructed
/// object, one of a type's properties, a field typed through an alias or a
/// default import) takes the method the bound declaration has, or one its
/// own `extends` chain has, and no other type's of the name, and a
/// constructed object of an ES5 constructor function the import binds the
/// method on that function's prototype, of two of the name; when neither
/// has it the type gives nothing, and a call on an object literal keeps the
/// literal's member (typescript's `customTransforms.ts` `host.writeFile`).
#[test]
fn a_type_read_through_the_import_takes_the_bound_declarations_chain_alone() {
    const BASE: &str = "export class Base {\n  run() { return 0; }\n}\n";
    const DERIVED: &str = "import { Base } from './base';\nexport class Widget extends Base {\n  other() { return 1; }\n}\n";
    const DECOY: &str = "export class Widget {\n  run() { return 2; }\n}\n";
    let project = Project::new()
        .file("package.json", APP)
        // An alias, a default import and a namespace import of a class that
        // inherits `run`; another `Widget` declares it.
        .file("a1/src/base.ts", BASE)
        .file("a1/src/a.ts", DERIVED)
        .file(
            "a1/src/d.ts",
            "import { Base } from './base';\nexport default class Widget extends Base {\n  other() { return 1; }\n}\n",
        )
        .file("a1/src/b.ts", DECOY)
        .file(
            "a1/src/alias.ts",
            "import { Widget as W } from './a';\nexport function aliased(w: W) {\n  return w.run();\n}\n",
        )
        .file(
            "a1/src/default.ts",
            "import D from './d';\nexport function defaulted(w: D) {\n  return w.run();\n}\n",
        )
        .file(
            "a1/src/ns.ts",
            "import * as lib from './a';\nexport function spaced(w: lib.Widget) {\n  return w.run();\n}\n",
        )
        // Fields typed through an alias and a default import.
        .file("a3/src/base.ts", BASE)
        .file("a3/src/a.ts", DERIVED)
        .file(
            "a3/src/d.ts",
            "import { Base } from './base';\nexport default class Widget extends Base {\n  other() { return 1; }\n}\n",
        )
        .file("a3/src/b.ts", DECOY)
        .file(
            "a3/src/holder.ts",
            "import { Widget as W } from './a';\nimport D from './d';\nexport class Holder {\n  private w: W;\n  private d: D;\n  viaAlias() {\n    return this.w.run();\n  }\n  viaDefault() {\n    return this.d.run();\n  }\n}\n",
        )
        // Two ES5 constructor functions of the name with a prototype method.
        .file(
            "p1/src/one.js",
            "function Params() {}\nParams.prototype.render = function render() { return 1; };\nmodule.exports = { Params };\n",
        )
        .file(
            "p1/src/two.js",
            "function Params() {}\nParams.prototype.render = function render() { return 2; };\nmodule.exports = { Params };\n",
        )
        .file(
            "p1/src/use.js",
            "const { Params } = require('./two');\nfunction use() { return new Params().render(); }\nmodule.exports = { use };\n",
        )
        // The alias's class has no `run` and nothing above it does.
        .file("a2/src/a.ts", "export class Widget {\n  other() { return 1; }\n}\n")
        .file("a2/src/b.ts", DECOY)
        .file(
            "a2/src/alias.ts",
            "import { Widget as W } from './a';\nexport function aliased(w: W) {\n  return w.run();\n}\n",
        )
        // An element of a field and a constructed object of an imported class
        // that inherits the method.
        .file("e1/src/base.ts", "export class Base {\n  save() { return 0; }\n  go() { return 0; }\n}\n")
        .file(
            "e1/src/a.ts",
            "import { Base } from './base';\nexport class Item extends Base {}\nexport class Runner extends Base {}\n",
        )
        .file(
            "e1/src/b.ts",
            "export class Item {\n  save() { return 2; }\n}\nexport class Runner {\n  go() { return 2; }\n}\n",
        )
        .file(
            "e1/src/use.ts",
            "import { Item, Runner } from './a';\nexport class Holder {\n  items: Item[] = [];\n  first() {\n    return this.items[0].save();\n  }\n  made() {\n    return new Runner().go();\n  }\n}\n",
        )
        // One of a type's properties, of a class that inherits the method.
        .file("x1/src/base-editor.ts", "export class BaseEditor {\n  focus() { return 0; }\n}\n")
        .file(
            "x1/src/editor.ts",
            "import { BaseEditor } from './base-editor';\nexport class Editor extends BaseEditor {}\n",
        )
        .file("x1/src/other.ts", "export class Editor {\n  focus() { return 2; }\n}\n")
        .file(
            "x1/src/widget.ts",
            "import { Editor } from './editor';\nexport interface Widget {\n  inputEditor: Editor;\n}\n",
        )
        .file(
            "x1/src/use.ts",
            "import { Widget } from './widget';\nexport function f(ed: Widget['inputEditor']) {\n  return ed.focus();\n}\n",
        )
        // A namespace's interface whose `writeFile` is a property signature,
        // and a class of the name elsewhere with such a method.
        .file(
            "n1/src/harness/fakesHosts.ts",
            "export class CompilerHost {\n  writeFile(f: string) { return f; }\n}\n",
        )
        .file(
            "n1/src/compiler/types.ts",
            "export interface CompilerHost {\n  writeFile: (f: string) => void;\n}\n",
        )
        .file(
            "n1/src/use.ts",
            "import * as ts from './compiler/types';\nexport function emitsCorrectly() {\n  const host: ts.CompilerHost = {\n    writeFile: (f: string) => { return; },\n  };\n  return host.writeFile('x');\n}\n",
        )
        .index();
    let graph = project.graph();
    for (file, function) in [
        ("a1/src/alias.ts", "aliased"),
        ("a1/src/default.ts", "defaulted"),
        ("a1/src/ns.ts", "spaced"),
    ] {
        assert_eq!(
            callees(graph, file, function),
            labels(&["a1/src/base.ts::Base::run"]),
            "{file}\n{}",
            graph.report()
        );
    }
    assert_eq!(
        callees(graph, "a2/src/alias.ts", "aliased"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
    for function in ["Holder::viaAlias", "Holder::viaDefault"] {
        assert_eq!(
            callees(graph, "a3/src/holder.ts", function),
            labels(&["a3/src/base.ts::Base::run"]),
            "{function}\n{}",
            graph.report()
        );
    }
    assert_eq!(
        callees(graph, "p1/src/use.js", "use"),
        labels(&["p1/src/two.js::render"]),
        "{}",
        graph.report()
    );
    assert_eq!(
        callees(graph, "e1/src/use.ts", "Holder::first"),
        labels(&["e1/src/base.ts::Base::save"]),
        "{}",
        graph.report()
    );
    assert_eq!(
        callees(graph, "e1/src/use.ts", "Holder::made"),
        labels(&["e1/src/base.ts::Base::go"]),
        "{}",
        graph.report()
    );
    assert_eq!(
        callees(graph, "x1/src/use.ts", "f"),
        labels(&["x1/src/base-editor.ts::BaseEditor::focus"]),
        "{}",
        graph.report()
    );
    assert_eq!(
        calls_at(graph, "n1/src/use.ts", 6),
        labels(&["n1/src/use.ts::emitsCorrectly::host::writeFile"]),
        "{}",
        graph.report()
    );
}

/// A receiver typed through an alias, a default import or a namespace
/// whose bound declaration lacks the method takes no other class's of the
/// name the receiver's name suggests (`widget` for `Widget`), one decoy or
/// two, a parameter, a local or a constructed object alike; nor does a
/// namespace's interface whose member is a property signature.
#[test]
fn a_strict_miss_through_the_import_takes_no_namesake_by_the_receivers_name() {
    const LACKS: &str = "export class Widget {\n  other() { return 0; }\n}\n";
    const LACKS_DEFAULT: &str = "export default class Widget {\n  other() { return 0; }\n}\n";
    const DECOY: &str = "export class Widget {\n  run() { return 1; }\n}\n";
    const DECOY_TWO: &str = "export class Widget {\n  run() { return 2; }\n}\n";
    let project = Project::new()
        .file("package.json", APP)
        .file("b1/src/a.ts", LACKS)
        .file("b1/src/b.ts", DECOY)
        .file("b1/src/c.ts", DECOY_TWO)
        .file(
            "b1/src/use.ts",
            "import { Widget as W } from './a';\nexport function f(widget: W) {\n  return widget.run();\n}\n",
        )
        .file("b2/src/a.ts", LACKS_DEFAULT)
        .file("b2/src/b.ts", DECOY)
        .file(
            "b2/src/use.ts",
            "import W from './a';\nexport function f(widget: W) {\n  return widget.run();\n}\n",
        )
        .file("b3/src/a.ts", LACKS)
        .file("b3/src/b.ts", DECOY)
        .file(
            "b3/src/use.ts",
            "import { Widget as W } from './a';\nexport function f(make: () => W) {\n  const widget: W = make();\n  return widget.run();\n}\n",
        )
        .file("b4/src/a.ts", LACKS)
        .file("b4/src/b.ts", DECOY)
        .file(
            "b4/src/use.ts",
            "import * as lib from './a';\nexport function f() {\n  const widget = new lib.Widget();\n  return widget.run();\n}\n",
        )
        .file("b5/src/a.ts", LACKS)
        .file("b5/src/b.ts", DECOY)
        .file(
            "b5/src/use.ts",
            "import * as lib from './a';\nexport function f(widget: lib.Widget) {\n  return widget.run();\n}\n",
        )
        .file(
            "b6/src/a.ts",
            "export interface Host {\n  writeFile: (name: string) => void;\n}\n",
        )
        .file(
            "b6/src/b.ts",
            "export class Host {\n  writeFile(name: string) { return 1; }\n}\n",
        )
        .file(
            "b6/src/use.ts",
            "import * as lib from './a';\nexport function f(host: lib.Host) {\n  return host.writeFile('x');\n}\n",
        )
        .index();
    let graph = project.graph();
    for dir in ["b1", "b2", "b4", "b5", "b6"] {
        assert_eq!(
            callees(graph, &format!("{dir}/src/use.ts"), "f"),
            Vec::<String>::new(),
            "{dir}\n{}",
            graph.report()
        );
    }
    assert_eq!(
        calls_at(graph, "b3/src/use.ts", 4),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
}

/// An indexed type the call's file declares, and no import binds, reads its
/// property in that declaration alone: a key it inherits, or lacks, takes
/// no other file's type of the name; a key it declares is read there.
#[test]
fn an_indexed_type_the_calls_file_declares_is_read_there_alone() {
    const EDITOR_A: &str = "export class EditorA {\n  focus() { return 1; }\n}\n";
    const EDITOR_B: &str = "export class EditorB {\n  focus() { return 2; }\n}\n";
    const OTHER: &str =
        "import { EditorB } from './eb';\nexport interface Widget {\n  inputEditor: EditorB;\n}\n";
    const CALL: &str = "export function f(ed: Widget['inputEditor']) {\n  return ed.focus();\n}\n";
    let project = Project::new()
        .file("package.json", APP)
        .file("c1/src/ea.ts", EDITOR_A)
        .file("c1/src/eb.ts", EDITOR_B)
        .file(
            "c1/src/base.ts",
            "import { EditorA } from './ea';\nexport interface BaseWidget {\n  inputEditor: EditorA;\n}\n",
        )
        .file("c1/src/other.ts", OTHER)
        .file(
            "c1/src/use.ts",
            &format!(
                "import {{ BaseWidget }} from './base';\ninterface Widget extends BaseWidget {{\n  extra: number;\n}}\n{CALL}"
            ),
        )
        .file("c2/src/eb.ts", EDITOR_B)
        .file("c2/src/other.ts", OTHER)
        .file(
            "c2/src/use.ts",
            &format!("interface Widget {{\n  extra: number;\n}}\n{CALL}"),
        )
        .file("c3/src/ea.ts", EDITOR_A)
        .file("c3/src/eb.ts", EDITOR_B)
        .file("c3/src/other.ts", OTHER)
        .file(
            "c3/src/use.ts",
            &format!(
                "import {{ EditorA }} from './ea';\ninterface Widget {{\n  inputEditor: EditorA;\n}}\n{CALL}"
            ),
        )
        .index();
    let graph = project.graph();
    for dir in ["c1", "c2"] {
        assert_eq!(
            callees(graph, &format!("{dir}/src/use.ts"), "f"),
            Vec::<String>::new(),
            "{dir}\n{}",
            graph.report()
        );
    }
    assert_eq!(
        callees(graph, "c3/src/use.ts", "f"),
        labels(&["c3/src/ea.ts::EditorA::focus"]),
        "{}",
        graph.report()
    );
}

/// `new C().m()` and `this.items[0].m()` on a class the call's file neither
/// imports nor declares, of which several files declare one, link nothing,
/// a namespace head nothing binds and a JS script alike; nor does an element
/// class imported from a package. One class of the name is that class for a
/// constructed object; a field's element class the call's file cannot see
/// links nothing however many files declare one, a library's alike (#1566,
/// as for a typed local).
#[test]
fn a_constructed_or_element_class_several_files_declare_unseen_links_nothing() {
    const RUNNER: &str = "export class Runner {\n  go() { return 2; }\n}\n";
    const RUNNER_TWO: &str = "export class Runner {\n  go() { return 3; }\n}\n";
    const ITEM: &str = "export class Item {\n  save() { return 2; }\n}\n";
    const ITEM_TWO: &str = "export class Item {\n  save() { return 3; }\n}\n";
    let project = Project::new()
        .file("package.json", "{\"name\":\"app\",\"dependencies\":{\"pkg\":\"1.0.0\"}}")
        .file("d1/src/b.ts", RUNNER)
        .file("d1/src/c.ts", RUNNER_TWO)
        .file(
            "d1/src/use.ts",
            "export function f() {\n  return new Runner().go();\n}\n",
        )
        .file(
            "d2/src/use.ts",
            "export function f() {\n  return new lib.Runner().go();\n}\n",
        )
        .file("d3/src/b.js", "class Runner {\n  go() { return 2; }\n}\n")
        .file("d3/src/c.js", "class Runner {\n  go() { return 3; }\n}\n")
        .file(
            "d3/src/use.js",
            "function f() {\n  return new Runner().go();\n}\n",
        )
        .file("d4/src/b.ts", ITEM)
        .file("d4/src/c.ts", ITEM_TWO)
        .file(
            "d4/src/use.ts",
            "export class Holder {\n  items: Item[] = [];\n  first() {\n    return this.items[0].save();\n  }\n}\n",
        )
        .file(
            "d5/src/use.ts",
            "import { Item } from 'pkg';\nexport class Holder {\n  items: Item[] = [];\n  first() {\n    return this.items[0].save();\n  }\n}\n",
        )
        .file("d6/src/b.ts", "export class Solo {\n  go() { return 1; }\n}\n")
        .file(
            "d6/src/use.ts",
            "export function f() {\n  return new Solo().go();\n}\n",
        )
        .file("d7/src/b.ts", "export class Lone {\n  save() { return 1; }\n}\n")
        .file(
            "d7/src/use.ts",
            "export class Holder {\n  items: Lone[] = [];\n  first() {\n    return this.items[0].save();\n  }\n}\n",
        )
        .file(
            "d8/lib/lib.a.d.ts",
            "interface Uint16Array {\n  fill(value: number): this;\n}\n",
        )
        .file(
            "d8/src/use.ts",
            "export class Holder {\n  items: Uint16Array[] = [];\n  first() {\n    return this.items[0].fill(0);\n  }\n}\n",
        )
        .index();
    let graph = project.graph();
    for (file, function) in [
        ("d1/src/use.ts", "f"),
        ("d2/src/use.ts", "f"),
        ("d3/src/use.js", "f"),
        ("d4/src/use.ts", "Holder::first"),
        ("d5/src/use.ts", "Holder::first"),
        ("d7/src/use.ts", "Holder::first"),
        ("d8/src/use.ts", "Holder::first"),
    ] {
        assert_eq!(
            callees(graph, file, function),
            Vec::<String>::new(),
            "{file}\n{}",
            graph.report()
        );
    }
    assert_eq!(
        callees(graph, "d6/src/use.ts", "f"),
        labels(&["d6/src/b.ts::Solo::go"]),
        "{}",
        graph.report()
    );
}

/// A call through an imported value whose declaration writes a
/// namespace's type takes that type only where the value's file binds the
/// namespace to a project declaration: winston's `winston.Logger` is a
/// package's, so `logger.warn()` keeps its edge to the value and takes no
/// project `Logger` interface's method; a project namespace's interface is
/// read.
#[test]
fn an_imported_values_namespace_type_is_read_only_where_the_import_binds_it() {
    let project = Project::new()
        .file(
            "package.json",
            "{\"name\":\"app\",\"dependencies\":{\"winston\":\"^3.0.0\"}}",
        )
        .file(
            "w1/ds/config/winston.ts",
            "import winston from 'winston';\nconst logger: winston.Logger = winston.createLogger({});\nexport default logger;\n",
        )
        .file(
            "w1/ds/app/memory.ts",
            "import logger from '../config/winston';\nexport function m() {\n  logger.warn('a');\n  logger.error('b');\n  logger.info('c');\n}\n",
        )
        .file(
            "w1/gw/types.ts",
            "export interface Logger {\n  info(m: string): void;\n  warn(m: string): void;\n  error(m: string): void;\n}\n",
        )
        .file(
            "w1/api/controller.ts",
            "interface Logger {\n  error(m: string): void;\n}\nexport const x = 1;\n",
        )
        .file(
            "w2/src/sys.ts",
            "export interface System {\n  readFile(p: string): string;\n}\n",
        )
        .file("w2/src/ns.ts", "export * from './sys';\n")
        .file(
            "w2/src/value.ts",
            "import * as ts from './ns';\nexport const sys: ts.System = make();\nfunction make(): any { return {}; }\n",
        )
        .file(
            "w2/src/use.ts",
            "import { sys } from './value';\nexport function u() {\n  return sys.readFile('x');\n}\n",
        )
        .file(
            "w2/src/decoy.ts",
            "export class System {\n  readFile(p: string) { return p; }\n}\n",
        )
        .index();
    let graph = project.graph();
    for line in 3..=5 {
        assert_eq!(
            calls_at(graph, "w1/ds/app/memory.ts", line),
            labels(&["w1/ds/config/winston.ts::logger"]),
            "line {line}\n{}",
            graph.report()
        );
    }
    assert_eq!(
        callees(graph, "w2/src/use.ts", "u"),
        labels(&["w2/src/sys.ts::System::readFile"]),
        "{}",
        graph.report()
    );
}

/// A default import types a receiver by the name written in the importing
/// file, looked up in the file the import binds, whatever export the
/// import's own edge names: redash's `import Sorter from "./Sorter"`, whose
/// file exports `compile` before `export default class Sorter`, types
/// `this._sorter`, `new Sorter()` and `s` as that `Sorter`, of two files'
/// `Sorter`s; `export default B` still binds `B`.
#[test]
fn a_default_import_types_by_the_written_name_in_the_file_it_binds() {
    const USE: &str = "import Sorter from \"./Sorter\";\nexport class Items {\n  constructor() {\n    this._sorter = new Sorter();\n  }\n  go() {\n    this._sorter.setField(1);\n    new Sorter().setField(2);\n    const s = new Sorter();\n    s.setField(3);\n  }\n}\n";
    let project = Project::new()
        .file("package.json", APP)
        .file(
            "f1/a/Sorter.js",
            "export function compile(x) { return x; }\nexport function parse(x) { return x; }\nexport default class Sorter {\n  setField(f) { this.f = f; }\n}\n",
        )
        .file("f1/a/Use.js", USE)
        .file(
            "f1/b/Sorter.js",
            "export default class Sorter {\n  setField(f) { this.f = f; }\n}\n",
        )
        .file("f1/b/Use.js", USE)
        .file(
            "f2/src/Sorter.js",
            "import { isString } from \"lodash\";\nexport function compile(field, reverse) {\n  return reverse ? '-' + field : field;\n}\nexport function parse(compiled) {\n  return { field: compiled };\n}\nexport default class Sorter {\n  field = null;\n  setField(value) {\n    this.field = isString(value) ? value : null;\n  }\n  toggleField(field) {\n    this.field = field;\n  }\n}\n",
        )
        .file(
            "f2/src/ItemsSource.js",
            "import Sorter from \"./Sorter\";\nexport class ItemsSource {\n  setState(state) {\n    this._sorter = new Sorter(state);\n  }\n  toggleSorting = (field) => {\n    this._sorter.toggleField(field);\n  };\n  setSorting = (field) => {\n    this._sorter.setField(field);\n  };\n}\n",
        )
        .file(
            "f3/src/x.ts",
            "export class A { run() { return 1; } }\nexport class B { run() { return 2; } }\nexport default B;\n",
        )
        .file(
            "f3/src/t.ts",
            "import T from './x';\nexport function typed(v: T) { return v.run(); }\n",
        )
        .index();
    let graph = project.graph();
    for dir in ["a", "b"] {
        for line in [7, 8, 10] {
            assert_eq!(
                calls_at(graph, &format!("f1/{dir}/Use.js"), line),
                vec![format!("f1/{dir}/Sorter.js::Sorter::setField")],
                "{dir} line {line}\n{}",
                graph.report()
            );
        }
    }
    assert_eq!(
        calls_at(graph, "f2/src/ItemsSource.js", 7),
        labels(&["f2/src/Sorter.js::Sorter::toggleField"]),
        "{}",
        graph.report()
    );
    assert_eq!(
        calls_at(graph, "f2/src/ItemsSource.js", 10),
        labels(&["f2/src/Sorter.js::Sorter::setField"]),
        "{}",
        graph.report()
    );
    assert_eq!(
        callees(graph, "f3/src/t.ts", "typed"),
        labels(&["f3/src/x.ts::B::run"]),
        "{}",
        graph.report()
    );
}

/// A library class two declaration files declare (`lib.*.d.ts` merging
/// `interface Uint16Array`, `Intl.NumberFormat`) is still that class for a
/// constructed object the call's file cannot see: the declarations are one
/// class, not namesakes that leave the call unresolved.
#[test]
fn a_constructed_library_class_two_declaration_files_declare_is_that_class() {
    let project = Project::new()
        .file("package.json", APP)
        .file(
            "g1/lib/lib.a.d.ts",
            "declare namespace Intl {\n  interface NumberFormat {\n    format(n: number): string;\n  }\n  var NumberFormat: { new (): NumberFormat };\n}\n",
        )
        .file(
            "g1/lib/lib.b.d.ts",
            "declare namespace Intl {\n  interface NumberFormat {\n    formatToParts(n: number): string[];\n  }\n}\n",
        )
        .file(
            "g1/src/use.ts",
            "export function f() {\n  return new Intl.NumberFormat().format(1);\n}\n",
        )
        .file(
            "g2/lib/lib.a.d.ts",
            "interface Uint16Array {\n  fill(v: number): Uint16Array;\n}\ndeclare var Uint16Array: { new (n: number): Uint16Array };\n",
        )
        .file(
            "g2/lib/lib.b.d.ts",
            "interface Uint16Array {\n  at(i: number): number;\n}\n",
        )
        .file(
            "g2/src/use.ts",
            "export function f() {\n  return new Uint16Array(2).fill(0);\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        callees(graph, "g1/src/use.ts", "f"),
        labels(&["g1/lib/lib.a.d.ts::NumberFormat::format"]),
        "{}",
        graph.report()
    );
    assert_eq!(
        callees(graph, "g2/src/use.ts", "f"),
        labels(&["g2/lib/lib.a.d.ts::Uint16Array::fill"]),
        "{}",
        graph.report()
    );
}

/// A class the call's file declares in a namespace, reached through an
/// import-equals alias of the namespace (`import Services = App.Services;
/// new Services.UserServices().getUserName()`, typescript's
/// `import_reference-to-type-alias.ts`), is the file's class for a
/// constructed object and a field element, whatever other file declares a
/// class of the name.
#[test]
fn a_class_the_calls_file_declares_in_a_namespace_is_that_class() {
    const NAMESPACE: &str = "export namespace App {\n  export namespace Services {\n    export class UserServices {\n      getUserName() { return 'a'; }\n    }\n    export class Item {\n      save() { return 1; }\n    }\n  }\n}\nimport Services = App.Services;\n";
    let project = Project::new()
        .file("package.json", APP)
        .file(
            "h1/src/use.ts",
            &format!(
                "{NAMESPACE}export function f() {{\n  return new Services.UserServices().getUserName();\n}}\nexport class Holder {{\n  items: Services.Item[] = [];\n  first() {{\n    return this.items[0].save();\n  }}\n}}\n"
            ),
        )
        .file(
            "h1/src/other.ts",
            "export class UserServices {\n  getUserName() { return 'b'; }\n}\nexport class Item {\n  save() { return 2; }\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        callees(graph, "h1/src/use.ts", "f"),
        labels(&["h1/src/use.ts::UserServices::getUserName"]),
        "{}",
        graph.report()
    );
    assert_eq!(
        callees(graph, "h1/src/use.ts", "Holder::first"),
        labels(&["h1/src/use.ts::Item::save"]),
        "{}",
        graph.report()
    );
}

/// A default import types a receiver by the name written in the importing
/// file when the bound file declares a class of that name, whatever class
/// the import's own edge names: `Sorter.ts` exports `class Helper` before
/// `export default class Sorter`, and `this._sorter`, `new Sorter()`, `s:
/// Sorter` and `t = new Sorter()` are that `Sorter` (upstream
/// `newReceiverClass`), in TypeScript and JavaScript alike.
#[test]
fn a_default_import_after_another_exported_class_types_by_the_written_name() {
    let project = Project::new()
        .file("package.json", APP)
        .file(
            "k1/src/Sorter.ts",
            "export class Helper {\n  help() { return 0; }\n}\nexport default class Sorter {\n  setField(f: number) { return f; }\n}\n",
        )
        .file(
            "k1/src/Use.ts",
            "import Sorter from './Sorter';\nexport class Items {\n  _sorter: Sorter;\n  constructor() {\n    this._sorter = new Sorter();\n  }\n  go() {\n    this._sorter.setField(1);\n    new Sorter().setField(2);\n    const s: Sorter = new Sorter();\n    s.setField(3);\n    const t = new Sorter();\n    t.setField(4);\n  }\n}\n",
        )
        .file(
            "k2/src/Sorter.js",
            "export class Helper {\n  help() { return 0; }\n}\nexport default class Sorter {\n  setField(f) { return f; }\n}\n",
        )
        .file(
            "k2/src/Use.js",
            "import Sorter from './Sorter';\nexport class Items {\n  _kept = new Sorter();\n  constructor() {\n    this._sorter = new Sorter();\n  }\n  go() {\n    this._sorter.setField(1);\n    this._kept.setField(2);\n    new Sorter().setField(3);\n    const t = new Sorter();\n    t.setField(4);\n  }\n}\n",
        )
        .index();
    let graph = project.graph();
    for (file, lines, target) in [
        (
            "k1/src/Use.ts",
            [8, 9, 11, 13],
            "k1/src/Sorter.ts::Sorter::setField",
        ),
        (
            "k2/src/Use.js",
            [8, 9, 10, 12],
            "k2/src/Sorter.js::Sorter::setField",
        ),
    ] {
        for line in lines {
            assert_eq!(
                calls_at(graph, file, line),
                labels(&[target]),
                "{file} line {line}\n{}",
                graph.report()
            );
        }
    }
}

/// A default import of a module that states its default (`export default
/// class WidgetImpl`, `export default WidgetImpl`) types a receiver as that
/// declaration, whatever else the module declares under the written name:
/// an interface (exported or not) or a type alias after the default, another
/// class `Widget`, or the interface the default implements. `this._w`, `new
/// Widget()`, `s: Widget` and `t = new Widget()` are `WidgetImpl`, in
/// TypeScript and JavaScript alike, as they are under another local name
/// (`import MyWidget`).
#[test]
fn a_default_import_of_a_stated_default_types_by_that_default() {
    const IMPL: &str = "export default class WidgetImpl {\n  render(f: number) { return f; }\n}\n";
    const IFACE: &str = "export interface Widget {\n  render(f: number): number;\n}\n";
    let use_ts = |name: &str| {
        format!(
            "import {name} from './Widget';\nexport class Items {{\n  _w: {name};\n  constructor() {{\n    this._w = new {name}();\n  }}\n  go() {{\n    this._w.render(1);\n    new {name}().render(2);\n    const s: {name} = new {name}();\n    s.render(3);\n    const t = new {name}();\n    t.render(4);\n  }}\n}}\n"
        )
    };
    let use_js = "import Widget from './Widget.js';\nexport class Items {\n  constructor() {\n    this._w = new Widget();\n  }\n  go() {\n    this._w.render(1);\n    new Widget().render(2);\n    const s = new Widget();\n    s.render(3);\n    const t = new Widget();\n    t.render(4);\n  }\n}\n";
    let ts = |widget: String| ("ts", widget, use_ts("Widget"), [8, 9, 11, 13]);
    let cases = [
        ("n1", ts(format!("{IMPL}{IFACE}"))),
        (
            "n2",
            ts(format!(
                "{IMPL}interface Widget {{\n  render(f: number): number;\n}}\n"
            )),
        ),
        (
            "n3",
            ts(format!(
                "{IMPL}export type Widget = {{\n  render(f: number): number;\n}};\n"
            )),
        ),
        (
            "n4",
            ts(format!(
                "{IMPL}export class Widget {{\n  render(f: number) {{ return -f; }}\n}}\n"
            )),
        ),
        (
            "n5",
            (
                "js",
                "export default class WidgetImpl {\n  render(f) { return f; }\n}\nexport class Widget {\n  render(f) { return -f; }\n}\n".to_string(),
                use_js.to_string(),
                [7, 8, 10, 12],
            ),
        ),
        (
            "n6",
            ts("class WidgetImpl {\n  render(f: number) { return f; }\n}\nexport class Widget {\n  render(f: number) { return -f; }\n}\nexport default WidgetImpl;\n".to_string()),
        ),
        (
            "n7",
            ts(format!(
                "{IFACE}export default class WidgetImpl implements Widget {{\n  render(f: number) {{ return f; }}\n}}\n"
            )),
        ),
        (
            "n8",
            ("ts", format!("{IMPL}{IFACE}"), use_ts("MyWidget"), [8, 9, 11, 13]),
        ),
    ];
    let mut project = Project::new().file("package.json", APP);
    for (dir, (ext, widget, user, _)) in &cases {
        project = project
            .file(&format!("{dir}/src/Widget.{ext}"), widget)
            .file(&format!("{dir}/src/Use.{ext}"), user);
    }
    let project = project.index();
    let graph = project.graph();
    for (dir, (ext, _, _, lines)) in &cases {
        for line in lines {
            assert_eq!(
                calls_at(graph, &format!("{dir}/src/Use.{ext}"), *line),
                vec![format!("{dir}/src/Widget.{ext}::WidgetImpl::render")],
                "{dir} line {line}\n{}",
                graph.report()
            );
        }
    }
}

/// The exported value of a module can share a name with an unrelated type.
/// A constructor alias still constructs the class on the right of the assignment.
#[test]
fn a_default_constructor_alias_ignores_a_namesake_interface() {
    let project = Project::new()
        .file("package.json", APP)
        .file("Widget.ts", "export class Widget { render() { return 2; } }\nexport interface WidgetImpl { render(): string; }\nconst WidgetImpl = Widget;\nexport default WidgetImpl;\n")
        .file("Use.ts", "import Widget from './Widget';\nexport function main() {\n  new Widget().render();\n  const w = new Widget();\n  w.render();\n}\n")
        .index();
    for line in [3, 5] {
        assert_eq!(
            calls_at(project.graph(), "Use.ts", line),
            vec!["Widget.ts::Widget::render"],
            "{}",
            project.graph().report()
        );
    }
}

/// The default class inherits its method. A class inside another function
/// declares one of its own, under the same class and method names.
#[test]
fn a_default_class_inherits_past_a_nested_namesake() {
    let project = Project::new()
        .file("package.json", APP)
        .file("Widget.ts", "class Widget { render() { return 2; } }\nexport default class WidgetImpl extends Widget {}\nexport function helper() {\n  class WidgetImpl { render() { return 'other'; } }\n  return WidgetImpl;\n}\n")
        .file("Use.ts", "import Widget from './Widget';\nexport function main() {\n  new Widget().render();\n  const w = new Widget();\n  w.render();\n}\n")
        .index();
    for line in [3, 5] {
        assert_eq!(
            calls_at(project.graph(), "Use.ts", line),
            vec!["Widget.ts::Widget::render"],
            "{}",
            project.graph().report()
        );
    }
}
