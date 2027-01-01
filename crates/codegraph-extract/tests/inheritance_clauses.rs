//! Supertype clauses each language writes: the `extends`/`implements`
//! references a declaration's heritage clause yields, by the name the
//! resolver binds.

use codegraph_core::types::{EdgeKind, Language};
use codegraph_extract::extract_source;

/// `(declaration, kind, supertype)` for every supertype reference in
/// `source`, sorted.
fn supertypes(path: &str, source: &str, language: Language) -> Vec<(String, EdgeKind, String)> {
    let result = extract_source(path, source, Some(language));
    let name_of = |id: &str| {
        result
            .nodes
            .iter()
            .find(|node| node.id == id)
            .map_or_else(|| id.to_string(), |node| node.name.clone())
    };
    let mut refs: Vec<_> = result
        .unresolved_references
        .iter()
        .filter(|r| matches!(r.reference_kind, EdgeKind::Extends | EdgeKind::Implements))
        .map(|r| {
            (
                name_of(&r.from_node_id),
                r.reference_kind,
                r.reference_name.clone(),
            )
        })
        .collect();
    refs.sort_by(|a, b| (&a.0, &a.2).cmp(&(&b.0, &b.2)));
    refs
}

fn extends(declaration: &str, supertype: &str) -> (String, EdgeKind, String) {
    (
        declaration.to_string(),
        EdgeKind::Extends,
        supertype.to_string(),
    )
}

/// G1 (upstream `b712e4de`): a C# `base_list` names the base class and the
/// interfaces in one list. Each entry is an `extends` reference; the resolver
/// turns the one that binds an interface into `implements`. Type arguments
/// and a `global::` alias are dropped, a qualified name is kept, a primary
/// constructor's arguments are not part of the name, and an enum's underlying
/// type is no supertype.
#[test]
fn csharp_base_lists_name_every_supertype() {
    let source = r#"namespace App
{
    public class Store : BaseStore, IStore { }
    public class Repo<T> : Base<T>, IRepo<T> where T : IEntity { }
    public struct Point : IComparable<Point>, System.IEquatable<Point> { }
    public interface IStore : IDisposable, global::App.IReadable { }
    public record Person(string Name) : Entity(Name), IHasName;
    public enum Flags : byte { None }
    public class Plain { }
}
"#;
    assert_eq!(
        supertypes("src/Store.cs", source, Language::CSharp),
        vec![
            extends("IStore", "App.IReadable"),
            extends("IStore", "IDisposable"),
            extends("Person", "Entity"),
            extends("Person", "IHasName"),
            extends("Point", "IComparable"),
            extends("Point", "System.IEquatable"),
            extends("Repo", "Base"),
            extends("Repo", "IRepo"),
            extends("Store", "BaseStore"),
            extends("Store", "IStore"),
        ]
    );
}

/// G5 (upstream `61153f96`): `@interface Sub : Base <Doer, Saver>` extends
/// its superclass and implements each protocol it adopts.
#[test]
fn objc_interfaces_name_their_superclass_and_protocols() {
    let source =
        "@interface Sub : Base <Doer, Saver>\n- (void)work;\n@end\n\n@interface Root\n@end\n";
    assert_eq!(
        supertypes("Sources/Sub.h", source, Language::ObjC),
        vec![
            extends("Sub", "Base"),
            ("Sub".to_string(), EdgeKind::Implements, "Doer".to_string()),
            ("Sub".to_string(), EdgeKind::Implements, "Saver".to_string()),
        ]
    );
}

/// G6 (upstream v1.0.1): a Python class's bases are `extends` refs, a dotted
/// base by its full path; a `metaclass=` keyword is no base. A subscripted
/// generic (`Generic[T]`) is an `extends` of its value (upstream
/// `3fca009e`), which the resolver leaves unbound when no project class
/// bears the name.
#[test]
fn python_class_bases_are_supertypes() {
    let source = "class Flask(Scaffold, mixins.Mixin, metaclass=Meta):\n    pass\n\n\nclass Box(Generic[T], Base):\n    pass\n\n\nclass Plain:\n    pass\n";
    assert_eq!(
        supertypes("app.py", source, Language::Python),
        vec![
            extends("Box", "Base"),
            extends("Box", "Generic"),
            extends("Flask", "Scaffold"),
            extends("Flask", "mixins.Mixin"),
        ]
    );
}

/// Upstream `3fca009e` (#2998): a parameterized base, `Base[str]`, is an
/// `extends` of the subscript's value, a dotted one by its full path, one
/// line or wrapped, nested type arguments and all, beside a keyword
/// argument, after a PEP 695 type parameter list (`bea5e205`); a subscript
/// of a subscript, a computed base and a base a class's factory builds
/// (`BaseManager.from_queryset(QuerySet)`) name none.
#[test]
fn python_parameterized_bases_extend_their_value() {
    let source = r#"class Plain(Base):
    pass


class Leaf(Base[str]):
    pass


class Nested(Base[list[int]]):
    pass


class Two(Pair[str, dict[str, int]]):
    pass


class Multi(
    Base[
        str
    ]
):
    pass


class Chained(Base[int][str]):
    pass


class Both(Mixin, Base[str]):
    pass


class Dotted(models.Base[int]):
    pass


class Keyword(Base[str], metaclass=Meta):
    pass


class Computed(make()[0]):
    pass


class Repo[T](Base[T]):
    pass


class Bounded[T: dict[str, int], *Ts, **P](Mixin, Base[T]):
    pass


class Manager(BaseManager.from_queryset(QuerySet)):
    pass
"#;
    assert_eq!(
        supertypes("app.py", source, Language::Python),
        vec![
            extends("Both", "Base"),
            extends("Both", "Mixin"),
            extends("Bounded", "Base"),
            extends("Bounded", "Mixin"),
            extends("Dotted", "models.Base"),
            extends("Keyword", "Base"),
            extends("Leaf", "Base"),
            extends("Multi", "Base"),
            extends("Nested", "Base"),
            extends("Plain", "Base"),
            extends("Repo", "Base"),
            extends("Two", "Pair"),
        ]
    );
}

/// G7: a PHP class extends its `base_clause` parent and implements each
/// interface of its `class_interface_clause`; an interface extends every
/// parent it lists. A qualified name binds by its last segment, the name a
/// class is stored under and a `use` import brings into scope.
#[test]
fn php_extends_and_implements_are_supertypes() {
    let source = "<?php\nnamespace App;\nclass Store extends \\App\\Base implements Contracts\\Saver, Countable {}\ninterface Saver extends Thing, Other {}\n";
    assert_eq!(
        supertypes("src/Store.php", source, Language::Php),
        vec![
            extends("Saver", "Other"),
            extends("Saver", "Thing"),
            extends("Store", "Base"),
            (
                "Store".to_string(),
                EdgeKind::Implements,
                "Countable".to_string()
            ),
            (
                "Store".to_string(),
                EdgeKind::Implements,
                "Saver".to_string()
            ),
        ]
    );
}

/// G10 (upstream `1244c621`, #2397): a Go struct's embedded field and an
/// interface's embedded interface are `extends` refs, named where they are
/// written: `*Head` (the `*` is its own token), `sync.Mutex` by `Mutex`, and
/// `Box[int]` by `Box`. A named field, a method, a type set (`~int |
/// float64`) and a predeclared type are not embeddings, but `error` is: an
/// interface with a method, which an embedding brings in like any type's
/// from outside the index (#2759).
#[test]
fn go_embedded_types_are_supertypes() {
    let source = "package db\n\ntype DB struct {\n\t*Head\n\tQueryable\n\tsync.Mutex\n\tBox[int]\n\tname string\n\terror\n\tany\n}\n\ntype IRouter interface {\n\tIRoutes\n\tio.Reader\n\tGroup(p string) *RouterGroup\n\t~int | float64\n}\n";
    assert_eq!(
        supertypes("db/db.go", source, Language::Go),
        vec![
            extends("DB", "Box"),
            extends("DB", "Head"),
            extends("DB", "Mutex"),
            extends("DB", "Queryable"),
            extends("DB", "error"),
            extends("IRouter", "IRoutes"),
            extends("IRouter", "Reader"),
        ]
    );
}

/// G12 (upstream #2145, `0ff11b36`): a Dart class extends its base and
/// implements every `with` mixin and `implements` interface, whether or not
/// it names a base; an enum mixes in and implements the same way, and a
/// mixin implements its interfaces (its `on` constraint is no supertype). A
/// mixin application `class A = B with M implements I;` is named `A` and has
/// the same supertypes. Type arguments and an import prefix are dropped.
#[test]
fn dart_supertypes_name_the_base_mixins_and_interfaces() {
    let source = "import 'package:base/base.dart' as p;\n\nclass Child extends Base with M1, M2 implements I1, I2 {}\nclass OnlyMixins with M3 {}\nclass Applied = Base with Mixer implements Face;\nclass Wrapped<T> = Shell<T> with Wm<T>;\nclass Generic<T> extends Box<Map<K, V>> with Mx<T>, My implements Ix<int>, Iy {}\nclass Prefixed extends p.Root with p.Pm implements p.Pi {}\nenum Mode with Em implements Ei { a }\nmixin Logging on Base implements Li {}\n";
    let implements = |declaration: &str, supertype: &str| {
        (
            declaration.to_string(),
            EdgeKind::Implements,
            supertype.to_string(),
        )
    };
    assert_eq!(
        supertypes("lib/child.dart", source, Language::Dart),
        vec![
            extends("Applied", "Base"),
            implements("Applied", "Face"),
            implements("Applied", "Mixer"),
            extends("Child", "Base"),
            implements("Child", "I1"),
            implements("Child", "I2"),
            implements("Child", "M1"),
            implements("Child", "M2"),
            extends("Generic", "Box"),
            implements("Generic", "Ix"),
            implements("Generic", "Iy"),
            implements("Generic", "Mx"),
            implements("Generic", "My"),
            implements("Logging", "Li"),
            implements("Mode", "Ei"),
            implements("Mode", "Em"),
            implements("OnlyMixins", "M3"),
            implements("Prefixed", "Pi"),
            implements("Prefixed", "Pm"),
            extends("Prefixed", "Root"),
            extends("Wrapped", "Shell"),
            implements("Wrapped", "Wm"),
        ]
    );
}

/// The supertype references a TypeScript or JavaScript declaration's
/// clauses yield, by name and position (upstream
/// `ts-interface-extends.test.ts`, "an interface's extends clause is read",
/// `e97012eb` #2726; `generic-supertypes.test.ts`, `8f8f04b7`): an
/// interface's `extends`, a class's `implements Store<string>` by the type's
/// name, a JavaScript class's `extends`, and an abstract method as a method.
mod typescript_and_javascript {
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
            let tsx = "interface Props extends Base<string> {}\nexport const App = (p: Props) => <main />;\n";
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
}
