//! Go binds a name to one import per file: an import named explicitly owns
//! its name, and an unaliased import whose last path element is that name is
//! bound only to the name goimports assumes for it (upstream
//! `go-import-alias-precedence.test.ts`, #2660). So `v3.` is the aliased
//! import beside `"github.com/cheggaaa/pb/v3"`, and `v2.` the project's
//! `site/v2` beside the standard library's `"math/rand/v2"`, whose package is
//! `rand`: a variable or an asserted local declared as `v2.Site` calls the
//! project's interface method. Each fixture runs with LF and with CRLF line
//! ends.

use super::support::{Graph, Indexed, NodeRow, Project};

/// `files` indexed as one project, each with `eol` line ends.
fn index(files: &[(&str, &str)], eol: &str) -> Indexed {
    let mut project = Project::new();
    for (path, source) in files {
        project = project.file(path, &source.replace('\n', eol));
    }
    project.index()
}

/// The one node named `name` in `file`, imports aside.
#[track_caller]
fn node_in<'g>(graph: &'g Graph, file: &str, name: &str) -> &'g NodeRow {
    let found: Vec<_> = graph
        .nodes
        .iter()
        .filter(|n| n.file_path == file && n.kind != "import" && n.name == name)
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

/// `resolved_by confidence` of each `calls` edge out of `name` in `file` to
/// `target` (a qualified name).
#[track_caller]
fn call_metadata(graph: &Graph, file: &str, name: &str, target: &str) -> Vec<String> {
    let id = &node_in(graph, file, name).id;
    graph
        .edges
        .iter()
        .filter(|e| e.kind == "calls" && &e.source == id)
        .filter(|e| {
            graph
                .node(&e.target)
                .is_some_and(|t| t.qualified_name == target)
        })
        .map(|e| {
            format!(
                "{} {}",
                e.resolved_by().unwrap_or("-"),
                e.confidence().map_or("-".to_string(), |c| c.to_string())
            )
        })
        .collect()
}

// ----- go-import-alias-precedence (#2660) ------------------------------------

/// Upstream `go-import-alias-precedence.test.ts`'s `MODULE`: etcd's
/// benchmark tool, with the unaliased import first in one file and second
/// in the other.
const ETCD: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module go.etcd.io/etcd

go 1.24
"#,
    ),
    (
        "client/v3/op.go",
        r#"package clientv3

type Op struct{}

type Client struct{}

func (c *Client) Do(op Op) error { return nil }

func OpGet(key string) Op { return Op{} }
"#,
    ),
    (
        "tools/benchmark/cmd/txn_mixed.go",
        r#"package cmd

import (
	"github.com/cheggaaa/pb/v3"

	v3 "go.etcd.io/etcd/client/v3"
)

type request struct {
	op v3.Op
}

func run(c *v3.Client, bar *pb.ProgressBar) error {
	return c.Do(v3.OpGet("k"))
}
"#,
    ),
    (
        "tools/benchmark/cmd/put.go",
        r#"package cmd

import (
	v3 "go.etcd.io/etcd/client/v3"
	"github.com/cheggaaa/pb/v3"
)

func put(bar *pb.ProgressBar) v3.Op {
	return v3.OpGet("k")
}
"#,
    ),
];

/// Upstream "`v3.` is the aliased import, whichever import comes first",
/// LF and CRLF.
#[test]
fn pr2660_a_go_import_named_explicitly_owns_its_name_whichever_comes_first() {
    for eol in ["\n", "\r\n"] {
        let project = index(ETCD, eol);
        let graph = project.graph();
        let label = if eol == "\n" { "LF" } else { "CRLF" };
        assert_eq!(
            links_from(graph, "tools/benchmark/cmd/txn_mixed.go", "request"),
            ["references client/v3/op.go:Op"],
            "{label}\n{}",
            graph.report()
        );
        assert_eq!(
            links_from(graph, "tools/benchmark/cmd/txn_mixed.go", "run"),
            [
                "calls client/v3/op.go:Client::Do",
                "calls client/v3/op.go:OpGet",
                "references client/v3/op.go:Client",
            ],
            "{label}\n{}",
            graph.report()
        );
        assert_eq!(
            links_from(graph, "tools/benchmark/cmd/put.go", "put"),
            [
                "calls client/v3/op.go:OpGet",
                "references client/v3/op.go:Op",
            ],
            "{label}\n{}",
            graph.report()
        );
    }
}

// ----- a standard-library import's last element beside an alias ------------

/// A project package `v2` imported under its name beside the standard
/// library's `"math/rand/v2"`, whose package is `rand`, listed first: the
/// declared and the asserted receiver are the project's `v2.Site`.
const SITE_V2: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module example.com/app

go 1.22
"#,
    ),
    (
        "site/v2/types.go",
        r#"package v2

type Site interface {
	Download(id string) ([]byte, error)
}
"#,
    ),
    (
        "watch/watch.go",
        r#"package watch

import (
	"math/rand/v2"

	v2 "example.com/app/site/v2"
)

func pick() v2.Site { return nil }

func fetch() {
	var site v2.Site
	site = pick()
	site.Download("x")
	_ = rand.IntN(3)
}

func fetchAsserted(v any) {
	s := v.(v2.Site)
	s.Download("y")
}
"#,
    ),
];

/// A variable declared as `v2.Site` and a local asserted to it call the
/// project interface's method, with the standard library's `rand/v2`
/// imported first; the standard library's call links nothing.
#[test]
fn pr2660_a_go_receiver_written_through_an_alias_beside_a_standard_versioned_import_is_the_projects()
 {
    for eol in ["\n", "\r\n"] {
        let project = index(SITE_V2, eol);
        let graph = project.graph();
        let label = if eol == "\n" { "LF" } else { "CRLF" };
        let calls = |name: &str| -> Vec<String> {
            links_from(graph, "watch/watch.go", name)
                .into_iter()
                .filter(|link| link.starts_with("calls "))
                .collect()
        };
        assert_eq!(
            calls("fetch"),
            [
                "calls site/v2/types.go:Site::Download",
                "calls watch/watch.go:pick"
            ],
            "{label}\n{}",
            graph.report()
        );
        assert_eq!(
            call_metadata(graph, "watch/watch.go", "fetch", "Site::Download"),
            ["instance-method 0.9"],
            "{label}\n{}",
            graph.report()
        );
        assert_eq!(
            calls("fetchAsserted"),
            ["calls site/v2/types.go:Site::Download"],
            "{label}\n{}",
            graph.report()
        );
    }
}

// ----- two unaliased imports with one last element -------------------------

/// The standard library's `"math/rand/v2"` and the project's `site/v2`,
/// both unaliased, so both are listed under `v2`, the standard library's
/// first as gofmt sorts it. The standard library's is package `rand`, so
/// `v2.` binds the project's `site/v2`: the receivers are typed by their
/// declarations through it.
const TWO_V2: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module example.com/app

go 1.22
"#,
    ),
    (
        "site/v2/types.go",
        r#"package v2

type Site interface {
	Download(id string) ([]byte, error)
}

type Op struct{}

func (o *Op) Run() {}
"#,
    ),
    (
        "watch/w.go",
        r#"package watch

import (
	"math/rand/v2"

	"example.com/app/site/v2"
)

func run(s v2.Site, op *v2.Op) {
	s.Download("x")
	op.Run()
	_ = rand.IntN(2)
}
"#,
    ),
];

/// A parameter declared through a package name two unaliased imports share
/// is a type of the project package the name binds: `op.Run()` and
/// `s.Download()` call the project methods of the types they are declared
/// with (the base linked `Op::Run` alone, at 0.8, by the receiver patterns).
#[test]
fn a_go_type_written_through_a_name_two_unaliased_imports_share_is_not_taken_for_an_outside_one() {
    for eol in ["\n", "\r\n"] {
        let project = index(TWO_V2, eol);
        let graph = project.graph();
        let label = if eol == "\n" { "LF" } else { "CRLF" };
        let calls: Vec<String> = links_from(graph, "watch/w.go", "run")
            .into_iter()
            .filter(|link| link.starts_with("calls "))
            .collect();
        assert_eq!(
            calls,
            [
                "calls site/v2/types.go:Op::Run",
                "calls site/v2/types.go:Site::Download"
            ],
            "{label}\n{}",
            graph.report()
        );
        for target in ["Op::Run", "Site::Download"] {
            assert_eq!(
                call_metadata(graph, "watch/w.go", "run", target),
                ["instance-method 0.9"],
                "{label} {target}\n{}",
                graph.report()
            );
        }
    }
}

// ----- the import a shared name binds -----------------------------------------

/// `api/v1` and `api/v2` each declare `Request` with `Validate`, and the
/// handler imports `"math/rand/v2"` (package `rand`) and the project's
/// `api/v2`, neither aliased: `v2.` is the project's `api/v2`, the one of
/// the two imports that can be package `v2`.
const API_VERSIONS: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module example.com/app

go 1.22
"#,
    ),
    (
        "api/v1/req.go",
        r#"package v1

type Request struct{}

func (r *Request) Validate() error { return nil }
"#,
    ),
    (
        "api/v2/req.go",
        r#"package v2

type Request struct{}

func (r *Request) Validate() error { return nil }
"#,
    ),
    (
        "svc/handler.go",
        r#"package svc

import (
	"math/rand/v2"

	"example.com/app/api/v2"
)

func handle(req *v2.Request) error {
	_ = rand.IntN(10)
	return req.Validate()
}
"#,
    ),
];

/// A receiver declared through a name an unaliased standard-library import
/// shares with one project import calls the method of the project
/// package's type, never another package's type of the name.
#[test]
fn a_go_receiver_written_through_a_shared_import_name_calls_the_project_packages_method() {
    for eol in ["\n", "\r\n"] {
        let project = index(API_VERSIONS, eol);
        let graph = project.graph();
        let label = if eol == "\n" { "LF" } else { "CRLF" };
        let links = links_from(graph, "svc/handler.go", "handle");
        assert!(
            links.contains(&"calls api/v2/req.go:Request::Validate".to_string()),
            "{label}\n{}",
            graph.report()
        );
        assert!(
            links.iter().all(|link| !link.contains("api/v1/")),
            "{label} {links:?}\n{}",
            graph.report()
        );
        assert_eq!(
            call_metadata(graph, "svc/handler.go", "handle", "Request::Validate"),
            ["instance-method 0.9"],
            "{label}\n{}",
            graph.report()
        );
    }
}

/// The project's `site/v2` declares `Op` with `Run` and `Job` with `Start`
/// but no `Stop`; packages `a` and `b`, which the callers don't import,
/// declare `Op::Run` and `Job::Start`/`Job::Stop`. `w/w.go` imports
/// `"math/rand/v2"` and `site/v2` unaliased; `ctl/ctl.go` imports `site/v2`
/// alone and makes the same calls.
const SITE_AND_NAMESAKES: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module example.com/app

go 1.22
"#,
    ),
    (
        "site/v2/types.go",
        r#"package v2

type Op struct{}

func (o *Op) Run() {}

type Job struct{}

func (j *Job) Start() {}

func NewOp() *Op { return &Op{} }
"#,
    ),
    (
        "a/a.go",
        r#"package a

type Op struct{}

func (o *Op) Run() {}
"#,
    ),
    (
        "b/b.go",
        r#"package b

type Job struct{}

func (j *Job) Start() {}

func (j *Job) Stop() {}
"#,
    ),
    (
        "w/w.go",
        r#"package w

import (
	"math/rand/v2"

	"example.com/app/site/v2"
)

var Default *v2.Op

func run(op *v2.Op, j *v2.Job) {
	op.Run()
	j.Start()
	j.Stop()
	_ = rand.IntN(2)
}

func shapes(context *v2.Op, x any) {
	Default.Run()
	context.Run()
	x.(*v2.Op).Run()
	o := x.(*v2.Op)
	o.Run()
	log := v2.NewOp()
	log.Run()
}
"#,
    ),
    (
        "ctl/ctl.go",
        r#"package ctl

import "example.com/app/site/v2"

var Default *v2.Op

func run(op *v2.Op, j *v2.Job) {
	op.Run()
	j.Start()
	j.Stop()
}

func shapes(context *v2.Op, x any) {
	Default.Run()
	context.Run()
	x.(*v2.Op).Run()
	o := x.(*v2.Op)
	o.Run()
	log := v2.NewOp()
	log.Run()
}
"#,
    ),
];

/// Through the shared name, the declared receivers, a package-level value,
/// a parameter named like a standard-library package, an asserted value, an
/// asserted local and a local a function of the package hands out all call
/// `site/v2`'s methods, as the file importing `site/v2` alone does; `j.Stop()`
/// links nothing, since `site/v2`'s `Job` has no `Stop`, and nothing reaches
/// packages `a` and `b`.
#[test]
fn go_calls_through_a_shared_import_name_answer_as_through_the_project_import_alone() {
    for eol in ["\n", "\r\n"] {
        let project = index(SITE_AND_NAMESAKES, eol);
        let graph = project.graph();
        let label = if eol == "\n" { "LF" } else { "CRLF" };
        let calls = |file: &str, name: &str| -> Vec<String> {
            links_from(graph, file, name)
                .into_iter()
                .filter(|link| link.starts_with("calls "))
                .collect()
        };
        for file in ["ctl/ctl.go", "w/w.go"] {
            assert_eq!(
                calls(file, "run"),
                [
                    "calls site/v2/types.go:Job::Start",
                    "calls site/v2/types.go:Op::Run"
                ],
                "{label} {file}\n{}",
                graph.report()
            );
            assert_eq!(
                calls(file, "shapes"),
                [
                    "calls site/v2/types.go:NewOp",
                    "calls site/v2/types.go:Op::Run"
                ],
                "{label} {file}\n{}",
                graph.report()
            );
            for name in ["run", "shapes"] {
                let links = links_from(graph, file, name);
                assert!(
                    links
                        .iter()
                        .all(|link| !link.contains(" a/") && !link.contains(" b/")),
                    "{label} {file} {name} {links:?}\n{}",
                    graph.report()
                );
            }
        }
        for (name, target) in [
            ("run", "Op::Run"),
            ("run", "Job::Start"),
            ("shapes", "Op::Run"),
            ("shapes", "NewOp"),
        ] {
            let mut shared = call_metadata(graph, "w/w.go", name, target);
            let mut alone = call_metadata(graph, "ctl/ctl.go", name, target);
            shared.sort();
            alone.sort();
            assert_eq!(shared, alone, "{label} {name} {target}\n{}", graph.report());
        }
        let mut alone = call_metadata(graph, "ctl/ctl.go", "shapes", "Op::Run");
        alone.sort();
        assert_eq!(
            alone,
            [
                "instance-method 0.8",
                "instance-method 0.9",
                "instance-method 0.9",
                "instance-method 0.9",
                "instance-method 0.9"
            ],
            "{label}\n{}",
            graph.report()
        );
    }
}

/// Two imports of the project's packages listed under one name (`api/v2`
/// and `site/v2`, both unaliased; Go would not compile the file): which
/// package `v2.` names can't be told, so nothing is linked through it,
/// neither by the package nor by the type's name anywhere in the project.
const TWO_PROJECT_V2: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module example.com/app

go 1.22
"#,
    ),
    (
        "api/v2/req.go",
        r#"package v2

type Request struct{}

func (r *Request) Validate() error { return nil }
"#,
    ),
    (
        "site/v2/types.go",
        r#"package v2

type Op struct{}

func (o *Op) Run() {}
"#,
    ),
    (
        "w/w.go",
        r#"package w

import (
	"example.com/app/api/v2"
	"example.com/app/site/v2"
)

func run(req *v2.Request, op *v2.Op) {
	req.Validate()
	op.Run()
}
"#,
    ),
];

/// Through a name two project imports share, no call links.
#[test]
fn a_go_name_two_project_imports_share_links_no_call() {
    for eol in ["\n", "\r\n"] {
        let project = index(TWO_PROJECT_V2, eol);
        let graph = project.graph();
        let label = if eol == "\n" { "LF" } else { "CRLF" };
        let calls: Vec<String> = links_from(graph, "w/w.go", "run")
            .into_iter()
            .filter(|link| link.starts_with("calls "))
            .collect();
        assert!(calls.is_empty(), "{label} {calls:?}\n{}", graph.report());
    }
}

/// `site/v2` declares no `Rand`; package `gen`, which the caller doesn't
/// import, declares `Rand::IntN`. The file would not compile.
const UNDECLARED_IN_ITS_PACKAGE: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module example.com/app

go 1.22
"#,
    ),
    (
        "site/v2/types.go",
        r#"package v2

type Op struct{}

func (o *Op) Run() {}
"#,
    ),
    (
        "gen/rand.go",
        r#"package gen

type Rand struct{}

func (r *Rand) IntN(n int) int { return n }
"#,
    ),
    (
        "w/w.go",
        r#"package w

import "example.com/app/site/v2"

func pick(r *v2.Rand, op *v2.Op) int {
	op.Run()
	return r.IntN(3)
}
"#,
    ),
];

/// A receiver typed through a project package that declares no type of the
/// name calls no method: its type is not looked up by its name in another
/// package.
#[test]
fn a_go_receiver_whose_project_package_declares_no_such_type_calls_no_method() {
    for eol in ["\n", "\r\n"] {
        let project = index(UNDECLARED_IN_ITS_PACKAGE, eol);
        let graph = project.graph();
        let label = if eol == "\n" { "LF" } else { "CRLF" };
        let calls: Vec<String> = links_from(graph, "w/w.go", "pick")
            .into_iter()
            .filter(|link| link.starts_with("calls "))
            .collect();
        assert_eq!(
            calls,
            ["calls site/v2/types.go:Op::Run"],
            "{label}\n{}",
            graph.report()
        );
    }
}

// ----- a type file the index does not hold ----------------------------------

/// An index root whose `max_file_size` keeps [`pb_types`] out.
const SIZE_LIMIT_CONFIG: &str = "[app]\nname = \"probe\"\n\n[indexing]\nmax_file_size = 400\n";

/// An index root that excludes `pb/types.pb.go`.
const EXCLUDE_CONFIG: &str =
    "[app]\nname = \"probe\"\n\n[indexing]\nexclude = [\"pb/types.pb.go\"]\n";

/// `pb`'s generated type file, over 400 bytes.
fn pb_types(declares: &str) -> String {
    format!(
        "package pb\n\n{}{declares}\n",
        "// Code generated by protoc-gen-go from the service's messages.\n".repeat(8)
    )
}

/// `Validate`, declared on `Request` beside its generated file.
const PB_EXT: &str = "package pb\n\nfunc (r *Request) Validate() error { return nil }\n";

/// A package of `pb`'s that declares no method on `Request`.
const PB_EXT_NONE: &str = "package pb\n\nfunc Helper() {}\n";

/// Another package's `Request`, with `Validate` and `Reset`.
const OTHER_REQUEST: &str = "package other\n\ntype Request struct{}\n\nfunc (r *Request) Validate() error { return nil }\n\nfunc (r *Request) Reset() {}\n";

/// A parameter, a method value through it, and a local of a composite
/// literal, each typed `pb.Request`.
const SVC_REQUESTS: &str = "package svc\n\nimport \"example.com/app/pb\"\n\nfunc h(req *pb.Request) error {\n\tf := req.Validate\n\t_ = f\n\treq.Reset()\n\treturn req.Validate()\n}\n\nfunc lit() error {\n\treq := &pb.Request{}\n\treturn req.Validate()\n}\n";

/// The fixture, with `config` as the index root's configuration, `types` as
/// `pb/types.pb.go` and `ext` as `pb/ext.go`.
fn not_indexed_type(config: &str, types: &str, ext: &str, eol: &str) -> Indexed {
    let files: [(&str, &str); 6] = [
        ("go.mod", "module example.com/app\n\ngo 1.22\n"),
        (".codegraph/config.toml", config),
        ("pb/types.pb.go", types),
        ("pb/ext.go", ext),
        ("other/req.go", OTHER_REQUEST),
        ("svc/h.go", SVC_REQUESTS),
    ];
    index(&files, eol)
}

/// A receiver typed through a project package whose type file the index
/// does not hold, over `max_file_size` or excluded, calls the methods the
/// package's other files declare on the name, and only those: the call,
/// the method value and the composite literal's local reach `pb/ext.go`'s
/// `Validate`, and `Reset`, which only another package's `Request`
/// declares, links nothing.
#[test]
fn a_go_receiver_whose_type_file_is_not_indexed_calls_its_packages_methods() {
    let types = pb_types("type Request struct{ Name string }");
    assert!(types.len() > 400);
    for (label, config) in [("size", SIZE_LIMIT_CONFIG), ("exclude", EXCLUDE_CONFIG)] {
        for eol in ["\n", "\r\n"] {
            let project = not_indexed_type(config, &types, PB_EXT, eol);
            let graph = project.graph();
            let label = format!("{label} {}", if eol == "\n" { "LF" } else { "CRLF" });
            assert!(
                graph.nodes.iter().all(|n| n.file_path != "pb/types.pb.go"),
                "{label}: the type file is not indexed\n{}",
                graph.report()
            );
            assert_eq!(
                links_from(graph, "svc/h.go", "h"),
                [
                    "calls pb/ext.go:Request::Validate",
                    "references pb/ext.go:Request::Validate",
                ],
                "{label}\n{}",
                graph.report()
            );
            assert_eq!(
                call_metadata(graph, "svc/h.go", "h", "Request::Validate"),
                ["instance-method 0.9"],
                "{label}\n{}",
                graph.report()
            );
            assert_eq!(
                links_from(graph, "svc/h.go", "lit"),
                ["calls pb/ext.go:Request::Validate"],
                "{label}\n{}",
                graph.report()
            );
        }
    }
}

/// A project package with neither a type of the name nor a method declared
/// on it, its other files indexed, holds no method for the receiver: no
/// call or method value through it links another package's.
#[test]
fn a_go_receiver_whose_package_has_neither_its_type_nor_its_methods_calls_no_method() {
    let types = pb_types("type Other struct{}");
    for eol in ["\n", "\r\n"] {
        let project = not_indexed_type(SIZE_LIMIT_CONFIG, &types, PB_EXT_NONE, eol);
        let graph = project.graph();
        let label = if eol == "\n" { "LF" } else { "CRLF" };
        for function in ["h", "lit"] {
            assert_eq!(
                links_from(graph, "svc/h.go", function),
                Vec::<String>::new(),
                "{label} {function}\n{}",
                graph.report()
            );
        }
    }
}
