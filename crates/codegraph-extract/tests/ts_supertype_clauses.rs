//! The supertype references a TypeScript or JavaScript declaration's
//! clauses yield, by name and position (upstream
//! `ts-interface-extends.test.ts`, "an interface's extends clause is read",
//! `e97012eb` #2726; `generic-supertypes.test.ts`, `8f8f04b7`): an
//! interface's `extends`, a class's `implements Store<string>` by the type's
//! name, a JavaScript class's `extends`, and an abstract method as a method.

use codegraph_core::types::{EdgeKind, Language, NodeKind};
use codegraph_extract::extract_source;

/// `<from> <kind> <name>@<line>:<column>` for every supertype reference of
/// `source`, in extraction order (upstream `supertypeRefs`).
fn supertype_refs(path: &str, source: &str, language: Language) -> Vec<String> {
    let result = extract_source(path, source, Some(language));
    result
        .unresolved_references
        .iter()
        .filter(|r| matches!(r.reference_kind, EdgeKind::Extends | EdgeKind::Implements))
        .map(|r| {
            let from = result
                .nodes
                .iter()
                .find(|node| node.id == r.from_node_id)
                .map_or_else(|| r.from_node_id.clone(), |node| node.name.clone());
            format!(
                "{from} {} {}@{}:{}",
                r.reference_kind.as_str(),
                r.reference_name,
                r.line,
                r.col
            )
        })
        .collect()
}

const SOURCE: &str = "interface A extends B, ns.C, Repo<T>, ns.D<string> {}
interface E<T extends object> extends F<T> {}
export default interface P extends Q {}
declare module 'pkg' {
  interface N extends O {}
}
declare global {
  interface Window extends Gadget {}
}
class G extends H implements L, ns.M {}
interface Commented extends B /* not a type */, C {}
";

/// Each supertype is a reference, a parameterized one by its name, with LF
/// and CRLF line ends alike.
#[test]
fn each_interface_supertype_is_a_reference_a_parameterized_one_by_its_name() {
    for crlf in [false, true] {
        let source = if crlf {
            SOURCE.replace('\n', "\r\n")
        } else {
            SOURCE.to_string()
        };
        assert_eq!(
            supertype_refs("src/types.ts", &source, Language::TypeScript),
            [
                "A extends B@1:20",
                "A extends ns.C@1:23",
                "A extends Repo@1:29",
                "A extends ns.D@1:38",
                // A type parameter's constraint is not a supertype.
                "E extends F@2:38",
                "P extends Q@3:35",
                "N extends O@5:22",
                "Window extends Gadget@8:27",
                // A class's clauses are read as before.
                "G extends H@10:16",
                "G implements L@10:29",
                "G implements ns.M@10:32",
                // A comment in the clause is not a supertype.
                "Commented extends B@11:28",
                "Commented extends C@11:48",
            ],
            "crlf={crlf}"
        );
        let tsx =
            "interface Props extends Base<string> {}\nexport const App = (p: Props) => <main />;\n";
        let tsx = if crlf {
            tsx.replace('\n', "\r\n")
        } else {
            tsx.to_string()
        };
        assert_eq!(
            supertype_refs("src/App.tsx", &tsx, Language::Tsx),
            ["Props extends Base@1:24"],
            "crlf={crlf}"
        );
    }
}

/// `implements Store<string>` names `Store`; a qualified parameterized type
/// keeps its qualifier (`8f8f04b7`).
#[test]
fn a_parameterized_implements_names_its_type() {
    assert_eq!(
        supertype_refs(
            "src/store.ts",
            "export class MapStore implements Store<string>, Named, ns.Other<number> {}\n",
            Language::TypeScript,
        ),
        [
            "MapStore implements Store@1:33",
            "MapStore implements Named@1:48",
            "MapStore implements ns.Other@1:55",
        ]
    );
}

/// A JavaScript class extends a name or a member expression as written; a
/// call (a mixin) is no supertype.
#[test]
fn a_javascript_class_extends_a_name_or_a_member_expression() {
    let source = "class Q extends P {}\nclass R extends React.Component {}\nclass M extends mixin(Base) {}\n";
    for (path, language) in [
        ("src/a.js", Language::JavaScript),
        ("src/a.jsx", Language::Jsx),
    ] {
        assert_eq!(
            supertype_refs(path, source, language),
            ["Q extends P@1:16", "R extends React.Component@2:16"],
            "{path}"
        );
    }
}

/// An abstract method is a method of its class, in `.ts` and `.tsx`, and
/// never a free function (upstream `ts-abstract-methods.test.ts`).
#[test]
fn an_abstract_method_is_a_method_of_its_class() {
    let source = "export abstract class ApiService {\n  abstract send(method: string, path: string): Promise<unknown>;\n  protected abstract nativeFetch(request: Request): Promise<Response>;\n  ping() {\n    return 1;\n  }\n}\n";
    for (path, language) in [
        ("src/api.service.ts", Language::TypeScript),
        ("src/api.service.tsx", Language::Tsx),
    ] {
        let result = extract_source(path, source, Some(language));
        let mut members: Vec<String> = result
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Method | NodeKind::Function))
            .map(|n| format!("{} {}", n.kind.as_str(), n.qualified_name))
            .collect();
        members.sort();
        assert_eq!(
            members,
            [
                "method ApiService::nativeFetch",
                "method ApiService::ping",
                "method ApiService::send",
            ],
            "{path}"
        );
    }
}
