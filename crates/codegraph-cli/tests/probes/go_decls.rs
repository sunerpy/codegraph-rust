//! Go declarations in an indexed module: a struct links the types its
//! fields are declared with (upstream `go-struct-field-refs.test.ts`,
//! #2655), an interface method the types its signature names
//! (`go-interface-method-types.test.ts`, #2659), and another package names
//! only what a package exports by its name's case: its exported variables
//! and constants (`go-package-value-exported.test.ts`, #3043), never a
//! method (`extraction.test.ts`, `90c5dc6f`). Each upstream fixture is a
//! project of its own, run with LF and with CRLF line ends where upstream
//! runs both.

use super::support::{Graph, Indexed, NodeRow, Project, codegraph};

/// The module of upstream's indexed struct-field tests: etcd's and gin's
/// shapes, with namesakes in a package that sorts first.
const FIELDS_MODULE: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module go.etcd.io/etcd

go 1.24
"#,
    ),
    (
        "alpha/names.go",
        r#"package alpha

type ResponseHeader struct{}

type KeyValue struct{}

type Context struct{}

type Config struct{}

type Client struct{}

type Op struct{}

type HandlersChain []int

type Engine struct{}

type node struct{}

type elem struct{}

type T struct{}

type Pod struct{}
"#,
    ),
    (
        "k8s/api/core/v1/types.go",
        r#"package v1

type Pod struct {
	Name string
}
"#,
    ),
    (
        "k8s/client-go/listers/generic.go",
        r#"package listers

type ResourceIndexer[T any] struct {
	items []T
}
"#,
    ),
    (
        "k8s/client-go/listers/core/v1/pod.go",
        r#"package v1

import (
	corev1 "go.etcd.io/etcd/k8s/api/core/v1"
	"go.etcd.io/etcd/k8s/client-go/listers"
)

type podLister struct {
	listers.ResourceIndexer[*corev1.Pod]
}
"#,
    ),
    (
        "api/v3/etcdserverpb/rpc.pb.go",
        r#"package etcdserverpb

import mvccpb "go.etcd.io/etcd/api/v3/mvccpb"

type ResponseHeader struct {
	Revision int64
}

type PutResponse struct {
	Header *ResponseHeader
}

type RangeResponse struct {
	Header *ResponseHeader
	Kvs    []*mvccpb.KeyValue
}
"#,
    ),
    (
        "api/v3/mvccpb/kv.pb.go",
        r#"package mvccpb

type KeyValue struct {
	Key []byte
}
"#,
    ),
    (
        "client/v3/client.go",
        r#"package clientv3

import (
	"context"

	pb "go.etcd.io/etcd/api/v3/etcdserverpb"
)

// A namesake of context.Context in the same file.
type Context struct{}

type Config struct{}

type Client struct {
	ctx    context.Context
	cfg    Config
	header *pb.ResponseHeader
}

func (c *Client) Header() *pb.ResponseHeader { return c.header }

func dial(c *Client) {}
"#,
    ),
    (
        "client/v3/ordering/kv.go",
        r#"package ordering

import "go.etcd.io/etcd/client/v3"

type Op struct{}

type kvOrdering struct {
	kv clientv3.Client
	op clientv3.Op
}
"#,
    ),
    (
        "gin/gin.go",
        r#"package gin

import "sync"

type HandlerFunc func(*Context)

type HandlersChain []HandlerFunc

type Context struct {
	handlers HandlersChain
	engine   *Engine
}

type Engine struct {
	pool  sync.Pool
	trees methodTrees
}

type methodTrees []methodTree

type methodTree struct {
	method string
	root   *node
}

type node struct {
	children []*node
	handlers HandlersChain
}

func (engine *Engine) handle(c *Context) {}
"#,
    ),
    (
        "pkg/adt/list.go",
        r#"package adt

// A namesake of the type parameter in its own package.
type T struct{}

type List[T any] struct {
	items []T
	head  *elem[T]
}

type elem[T any] struct {
	next *elem[T]
	val  T
}
"#,
    ),
];

/// The module of upstream's indexed interface-method tests.
const IFACE_MODULE: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module go.etcd.io/etcd

go 1.24
"#,
    ),
    (
        "alpha/names.go",
        r#"package alpha

type OpOption struct{}

type PutResponse struct{}

type T struct{}
"#,
    ),
    (
        "api/v3/etcdserverpb/rpc.pb.go",
        r#"package etcdserverpb

type ResponseHeader struct{}
"#,
    ),
    (
        "client/v3/kv.go",
        r#"package clientv3

import (
	"context"

	pb "go.etcd.io/etcd/api/v3/etcdserverpb"
)

type PutResponse struct {
	Header *pb.ResponseHeader
}

type Op struct{}

type OpOption func(*Op)

type KV interface {
	Put(ctx context.Context, key, val string, opts ...OpOption) (*PutResponse, error)
}

type T struct{}

type Getter[T any] interface {
	Get(key string) (T, error)
}
"#,
    ),
    (
        "server/store.go",
        r#"package server

import (
	"context"

	clientv3 "go.etcd.io/etcd/client/v3"
)

func save(ctx context.Context, kv clientv3.KV) {
	kv.Put(ctx, "k", "v")
}
"#,
    ),
];

/// Upstream `go-package-value-exported.test.ts`'s `PACKAGE_A`.
const PACKAGE_A: &str = r#"package a

// Hook is a package-level function value.
var Hook = func() int { return 1 }

var (
	// GroupedHook sits in a var group.
	GroupedHook = func() int { return 2 }
	grouped     = 0
)

var hidden = func() int { return 3 }

var Typed, second int

const Limit = 3

const (
	ModeA = iota
	modeB
)

type Client struct{}

func (c *Client) Do() int { return 4 }

func helper() int { return Hook() + hidden() + grouped }
"#;

/// Upstream `go-package-value-exported.test.ts`'s `PACKAGE_B`.
const PACKAGE_B: &str = r#"package b

import "example.com/app/a"

func Use() int {
	return a.Hook() + a.GroupedHook() + a.Limit + a.hidden()
}
"#;

/// `files` indexed as one project, each with `eol` line ends.
fn index(files: &[(&str, &str)], eol: &str) -> Indexed {
    let mut project = Project::new();
    for (path, source) in files {
        project = project.file(path, &source.replace('\n', eol));
    }
    project.index()
}

/// The one node named `name` in `file` whose qualified name is `name` or
/// ends `::name`, imports aside.
#[track_caller]
fn node_in<'g>(graph: &'g Graph, file: &str, name: &str) -> &'g NodeRow {
    let found: Vec<_> = graph
        .nodes
        .iter()
        .filter(|n| {
            n.file_path == file
                && n.kind != "import"
                && (n.qualified_name == name || n.name == name && !name.contains("::"))
        })
        .collect();
    assert_eq!(found.len(), 1, "{name} in {file}\n{}", graph.report());
    found[0]
}

/// `kind file:qualifiedName` of each edge but `contains` out of `name` in
/// `file`, sorted and deduplicated (upstream's `linksFrom`).
#[track_caller]
fn links_from(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let id = &node_in(graph, file, name).id;
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| e.kind != "contains" && &e.source == id)
        .filter_map(|e| graph.node(&e.target).map(|t| (e.kind.as_str(), t)))
        .map(|(kind, t)| format!("{kind} {}:{}", t.file_path, t.qualified_name))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `kind name` of every reference out of `name` in `file` that resolution
/// left unresolved, sorted (upstream's `unresolvedFrom`).
#[track_caller]
fn unresolved_from(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let id = &node_in(graph, file, name).id;
    let mut out: Vec<String> = graph
        .unresolved
        .iter()
        .filter(|r| &r.from_node_id == id)
        .map(|r| format!("{} {}", r.reference_kind, r.reference_name))
        .collect();
    out.sort();
    out
}

/// `file:qualifiedName` of every node `codegraph impact --depth 3` reaches
/// from `name` in `file`, sorted (upstream's `getImpactRadius(id, 3)`).
fn impact_of(project: &Indexed, file: &str, name: &str) -> Vec<String> {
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
        .map(|n| format!("{}:{}", n.file_path, n.qualified_name))
        .collect();
    out.sort();
    out.dedup();
    out
}

// ----- a struct links its fields' types (#2655) ----------------------------

/// Upstream "an indexed Go module links its struct fields' types", LF and
/// CRLF: each type in its own package, through an import that package's,
/// through an outside package or one the index does not know nothing; a
/// struct naming itself has no edge or row for its name; an embedded
/// generic is a supertype and its type arguments references; a generic
/// struct's type parameters are no types; impact on a type reaches the
/// structs that hold it and their users; no field is a node.
#[test]
fn pr2655_an_indexed_go_module_links_its_struct_fields_types() {
    for eol in ["\n", "\r\n"] {
        let project = index(FIELDS_MODULE, eol);
        let graph = project.graph();
        let report = graph.report();
        let label = if eol == "\n" { "LF" } else { "CRLF" };
        let links = |file: &str, name: &str| links_from(graph, file, name);
        let unresolved = |file: &str, name: &str| unresolved_from(graph, file, name);
        assert_eq!(
            links("api/v3/etcdserverpb/rpc.pb.go", "PutResponse"),
            ["references api/v3/etcdserverpb/rpc.pb.go:ResponseHeader"],
            "{label}\n{report}"
        );
        assert_eq!(
            links("api/v3/etcdserverpb/rpc.pb.go", "RangeResponse"),
            [
                "references api/v3/etcdserverpb/rpc.pb.go:ResponseHeader",
                "references api/v3/mvccpb/kv.pb.go:KeyValue",
            ],
            "{label}"
        );
        assert_eq!(
            links("gin/gin.go", "Context"),
            [
                "references gin/gin.go:Engine",
                "references gin/gin.go:HandlersChain",
            ],
            "{label}"
        );
        assert_eq!(
            links("gin/gin.go", "methodTree"),
            ["references gin/gin.go:node"],
            "{label}"
        );
        // `context.Context` is neither the same file's Context nor alpha's;
        // `sync.Pool` is no project type.
        assert_eq!(
            links("client/v3/client.go", "Client"),
            [
                "references api/v3/etcdserverpb/rpc.pb.go:ResponseHeader",
                "references client/v3/client.go:Config",
            ],
            "{label}"
        );
        assert_eq!(
            unresolved("client/v3/client.go", "Client"),
            ["references Context"],
            "{label}"
        );
        assert_eq!(
            links("gin/gin.go", "Engine"),
            ["references gin/gin.go:methodTrees"],
            "{label}"
        );
        assert_eq!(
            links("gin/gin.go", "node"),
            ["references gin/gin.go:HandlersChain"],
            "{label}"
        );
        assert!(unresolved("gin/gin.go", "node").is_empty(), "{label}");
        assert_eq!(
            links("k8s/client-go/listers/core/v1/pod.go", "podLister"),
            [
                "extends k8s/client-go/listers/generic.go:ResourceIndexer",
                "references k8s/api/core/v1/types.go:Pod",
            ],
            "{label}\n{report}"
        );
        assert_eq!(
            links("pkg/adt/list.go", "List"),
            ["references pkg/adt/list.go:elem"],
            "{label}"
        );
        assert!(links("pkg/adt/list.go", "elem").is_empty(), "{label}");
        assert!(unresolved("pkg/adt/list.go", "List").is_empty(), "{label}");
        assert!(unresolved("pkg/adt/list.go", "elem").is_empty(), "{label}");
        // `clientv3` is the package, though the index knows the import as
        // `v3` or `client`: neither the file's own `Op` nor alpha's.
        assert!(
            links("client/v3/ordering/kv.go", "kvOrdering").is_empty(),
            "{label}\n{report}"
        );
        assert_eq!(
            unresolved("client/v3/ordering/kv.go", "kvOrdering"),
            ["references Client", "references Op"],
            "{label}"
        );
        assert_eq!(
            impact_of(&project, "k8s/api/core/v1/types.go", "Pod"),
            [
                "k8s/api/core/v1/types.go:Pod",
                "k8s/client-go/listers/core/v1/pod.go:podLister",
            ],
            "{label}"
        );
        assert_eq!(
            impact_of(&project, "api/v3/etcdserverpb/rpc.pb.go", "ResponseHeader"),
            [
                "api/v3/etcdserverpb/rpc.pb.go:PutResponse",
                "api/v3/etcdserverpb/rpc.pb.go:RangeResponse",
                "api/v3/etcdserverpb/rpc.pb.go:ResponseHeader",
                "client/v3/client.go:Client",
                "client/v3/client.go:Client::Header",
                "client/v3/client.go:dial",
            ],
            "{label}"
        );
        assert_eq!(
            impact_of(&project, "gin/gin.go", "HandlersChain"),
            [
                "gin/gin.go:Context",
                "gin/gin.go:Engine::handle",
                "gin/gin.go:HandlerFunc",
                "gin/gin.go:HandlersChain",
                "gin/gin.go:methodTree",
                "gin/gin.go:methodTrees",
                "gin/gin.go:node",
            ],
            "{label}"
        );
        assert!(
            graph.nodes.iter().all(|n| n.kind != "field"),
            "{label}\n{report}"
        );
    }
}

/// Upstream "a field's type declared after the index links on sync": the
/// struct links the type once its file is added.
#[test]
fn pr2655_a_go_fields_type_declared_after_the_index_links_on_sync() {
    let mut project = Project::new()
        .file("go.mod", "module example.com/app\n\ngo 1.24\n")
        .file(
            "store/store.go",
            "package store\n\ntype Store struct {\n\tidx *Index\n}\n",
        )
        .index();
    assert!(links_from(project.graph(), "store/store.go", "Store").is_empty());
    project.write("store/index.go", "package store\n\ntype Index struct{}\n");
    let graph = project.sync();
    assert_eq!(
        links_from(graph, "store/store.go", "Store"),
        ["references store/index.go:Index"],
        "{}",
        graph.report()
    );
}

// ----- an interface method links its signature's types (#2659) -------------

/// Upstream "an indexed Go module links its interface methods' types", LF
/// and CRLF: its own package's types and nothing for an outside package; a
/// generic interface's own type parameter is no type; impact on a type
/// reaches the interface methods that name it and the callers that go
/// through them.
#[test]
fn pr2659_an_indexed_go_module_links_its_interface_methods_types() {
    for eol in ["\n", "\r\n"] {
        let project = index(IFACE_MODULE, eol);
        let graph = project.graph();
        let report = graph.report();
        let label = if eol == "\n" { "LF" } else { "CRLF" };
        assert_eq!(
            links_from(graph, "client/v3/kv.go", "KV::Put"),
            [
                "references client/v3/kv.go:OpOption",
                "references client/v3/kv.go:PutResponse",
            ],
            "{label}\n{report}"
        );
        assert!(
            links_from(graph, "client/v3/kv.go", "Getter::Get").is_empty(),
            "{label}"
        );
        assert!(
            unresolved_from(graph, "client/v3/kv.go", "Getter::Get").is_empty(),
            "{label}"
        );
        assert_eq!(
            impact_of(&project, "client/v3/kv.go", "OpOption"),
            [
                "client/v3/kv.go:KV::Put",
                "client/v3/kv.go:OpOption",
                "server/store.go:save",
            ],
            "{label}"
        );
    }
}

// ----- another package names what a package exports ------------------------

/// `kind file:name` of each `calls` edge out of `name` in `file`, sorted
/// (upstream's `callsFrom`).
fn calls_from(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let id = &node_in(graph, file, name).id;
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| e.kind == "calls" && &e.source == id)
        .filter_map(|e| graph.node(&e.target))
        .map(|t| format!("calls {}:{}", t.file_path, t.name))
        .collect();
    out.sort();
    out
}

/// Upstream `go-package-value-exported.test.ts`'s indexed half, LF and
/// CRLF: `a.Hook()` and `a.GroupedHook()` call the variables package `a`
/// exports, an unexported one stays inside its package, and calls inside the
/// package still reach its variables.
#[test]
fn pr3043_a_call_through_another_package_reaches_its_exported_variable() {
    for eol in ["\n", "\r\n"] {
        let project = index(
            &[
                ("go.mod", "module example.com/app\n\ngo 1.21\n"),
                ("a/a.go", PACKAGE_A),
                ("b/b.go", PACKAGE_B),
            ],
            eol,
        );
        let graph = project.graph();
        let report = graph.report();
        assert_eq!(
            calls_from(graph, "b/b.go", "Use"),
            ["calls a/a.go:GroupedHook", "calls a/a.go:Hook"],
            "{eol:?}\n{report}"
        );
        let use_id = &node_in(graph, "b/b.go", "Use").id;
        let unresolved: Vec<&str> = graph
            .unresolved
            .iter()
            .filter(|r| &r.from_node_id == use_id && r.reference_kind == "calls")
            .map(|r| r.reference_name.as_str())
            .collect();
        assert_eq!(unresolved, ["a.hidden"], "{eol:?}\n{report}");
        assert_eq!(
            calls_from(graph, "a/a.go", "helper"),
            ["calls a/a.go:Hook", "calls a/a.go:hidden"],
            "{eol:?}"
        );
    }
}

/// The module of upstream's "Go: a call through a package stays on its
/// function, not an exported method of that name": the method comes first,
/// so a lookup by name meets it before the function.
const APPLOG: &str = "package applog\n\ntype Logger struct{}\n\nfunc (l *Logger) Infof(format string) {}\n\nfunc Infof(format string) {}\n";

/// `<line> <kind> <qualified name>` of each `calls` edge out of `name` in
/// `file`, sorted.
fn calls_by_line(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let id = &node_in(graph, file, name).id;
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| e.kind == "calls" && &e.source == id)
        .filter_map(|e| Some((e.line?, graph.node(&e.target)?)))
        .map(|(line, t)| format!("{line} {} {}", t.kind, t.qualified_name))
        .collect();
    out.sort();
    out
}

/// Upstream `extraction.test.ts` "Go: a call through a package stays on its
/// function, not an exported method of that name", its package half: an
/// exported method is no member of its package, whichever a lookup by name
/// meets first.
#[test]
fn n48_a_go_call_through_a_package_stays_on_its_function() {
    let project = Project::new()
        .file("go.mod", "module example.com/app\n\ngo 1.22\n")
        .file("applog/log.go", APPLOG)
        .file(
            "svc/use.go",
            "package svc\n\nimport \"example.com/app/applog\"\n\nfunc Use() {\n\tapplog.Infof(\"x\")\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        calls_by_line(graph, "svc/use.go", "Use"),
        ["6 function Infof"],
        "{}",
        graph.report()
    );
}

/// The same, whole: the call through a parameter of the package's type is
/// the method's (upstream's case also needs #2706, B-GO2's A 74).
#[test]
#[ignore = "B-GO2: A 74 (#2706) types a parameter declared through another package"]
fn n48_a_go_call_through_a_package_stays_on_its_function_and_a_value_on_its_method() {
    let project = Project::new()
        .file("go.mod", "module example.com/app\n\ngo 1.22\n")
        .file("applog/log.go", APPLOG)
        .file(
            "svc/use.go",
            "package svc\n\nimport \"example.com/app/applog\"\n\nfunc Use(l *applog.Logger) {\n\tapplog.Infof(\"x\")\n\tl.Infof(\"y\")\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        calls_by_line(graph, "svc/use.go", "Use"),
        ["6 function Infof", "7 method Logger::Infof"],
        "{}",
        graph.report()
    );
}

/// A package whose only declaration of a name is an exported method has no
/// member of that name: `applog.Flush()` links to nothing, in either order of
/// the package's files.
#[test]
fn n48_a_go_package_with_only_a_method_of_the_name_has_no_such_member() {
    for (first, second) in [
        ("applog/a.go", "applog/b.go"),
        ("applog/b.go", "applog/a.go"),
    ] {
        let project = Project::new()
            .file("go.mod", "module example.com/app\n\ngo 1.22\n")
            .file(
                first,
                "package applog\n\ntype Logger struct{}\n\nfunc (l *Logger) Flush() {}\n",
            )
            .file(second, "package applog\n\nfunc Infof(format string) {}\n")
            .file(
                "svc/use.go",
                "package svc\n\nimport \"example.com/app/applog\"\n\nfunc Use() {\n\tapplog.Flush()\n\tapplog.Infof(\"x\")\n}\n",
            )
            .index();
        let graph = project.graph();
        assert_eq!(
            calls_by_line(graph, "svc/use.go", "Use"),
            ["7 function Infof"],
            "{first}\n{}",
            graph.report()
        );
        assert_eq!(
            graph
                .unresolved_matching("Use", "calls", "applog.Flush")
                .len(),
            1,
            "{first}\n{}",
            graph.report()
        );
    }
}

// ----- what a sync leaves ---------------------------------------------------

/// A doc comment a blank line now separates from its declaration documents
/// nothing once synced, and one written right above it again documents it
/// (memory: a blank line, not a comment, moves it apart).
#[test]
fn pr2678_a_go_doc_comment_a_sync_separates_by_a_blank_line_documents_nothing() {
    let documented =
        "package shapes\n\n// Area is documented right above.\nfunc Area() int { return 0 }\n";
    let detached =
        "package shapes\n\n// Area is documented right above.\n\nfunc Area() int { return 0 }\n";
    let mut project = Project::new().file("shapes/shapes.go", documented).index();
    let doc = |graph: &Graph| node_in(graph, "shapes/shapes.go", "Area").docstring.clone();
    assert_eq!(
        doc(project.graph()).as_deref(),
        Some("Area is documented right above.")
    );
    project.write("shapes/shapes.go", detached);
    assert_eq!(doc(project.sync()), None);
    project.write("shapes/shapes.go", documented);
    assert_eq!(
        doc(project.sync()).as_deref(),
        Some("Area is documented right above.")
    );
}

/// An exported variable renamed to a lowercase name leaves another package's
/// call through it unlinked once synced, and named in uppercase again links
/// it.
#[test]
fn pr3043_a_go_variable_a_sync_unexports_stays_inside_its_package() {
    let exported = "package a\n\nvar Hook = func() int { return 1 }\n";
    let unexported = "package a\n\nvar hOOK = func() int { return 1 }\n";
    let mut project = Project::new()
        .file("go.mod", "module example.com/app\n\ngo 1.21\n")
        .file("a/a.go", exported)
        .file(
            "b/b.go",
            "package b\n\nimport \"example.com/app/a\"\n\nfunc Use() int {\n\treturn a.Hook() + a.hOOK()\n}\n",
        )
        .index();
    assert_eq!(
        calls_from(project.graph(), "b/b.go", "Use"),
        ["calls a/a.go:Hook"],
        "{}",
        project.graph().report()
    );
    project.write("a/a.go", unexported);
    let graph = project.sync();
    assert!(
        calls_from(graph, "b/b.go", "Use").is_empty(),
        "{}",
        graph.report()
    );
    project.write("a/a.go", exported);
    let graph = project.sync();
    assert_eq!(calls_from(graph, "b/b.go", "Use"), ["calls a/a.go:Hook"]);
}
