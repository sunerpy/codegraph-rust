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
/// first as gofmt sorts it. Which package `v2.` names can't be told from
/// the imports, so no type written through it is taken for one from
/// outside the project: the receivers are typed by their declarations, as
/// a type written through a package the imports can't place is.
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
/// is not judged a type from outside the project: `op.Run()` and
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
