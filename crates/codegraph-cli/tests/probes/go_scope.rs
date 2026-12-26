//! What the Go scope reader tells resolution about a receiver: a local bound
//! from a type assertion has the asserted type (upstream
//! `go-asserted-locals.test.ts`, #2478); a parameter or local named like a
//! standard-library package is that variable (`go-stdlib-named-locals`,
//! #2489), and a project package of such a name is the project's
//! (`go-stdlib-named-package`, `16f2d357`); a standard method name is read by
//! the receiver's declaration (`go-std-method-receivers`, #2664); a
//! package-level variable or constant by its spec (`go-package-value-receivers`,
//! #2667); every declared receiver by the type it is written as
//! (`go-declared-receiver`, #2706); and a case clause's names end with the
//! clause (`go-local-shadows-function`, #2597). Each upstream file is a
//! project of its own.

use super::support::{Graph, Indexed, Project};

/// `files` indexed as one project.
fn index(files: &[(&str, &str)]) -> Indexed {
    let mut project = Project::new();
    for (path, source) in files {
        project = project.file(path, source);
    }
    project.index()
}

/// The source of `file` among `files`.
fn source_of<'f>(files: &'f [(&str, &str)], file: &str) -> &'f str {
    files
        .iter()
        .find(|(path, _)| *path == file)
        .map(|(_, source)| *source)
        .unwrap_or_else(|| panic!("no {file}"))
}

/// The 1-based line of `file` holding `snippet`.
#[track_caller]
fn line_of(files: &[(&str, &str)], file: &str, snippet: &str) -> i64 {
    let at = source_of(files, file)
        .split('\n')
        .position(|line| line.contains(snippet))
        .unwrap_or_else(|| panic!("no {snippet} in {file}"));
    i64::try_from(at + 1).unwrap()
}

/// Mismatches collected over one project, reported together.
#[derive(Default)]
struct Checks {
    failed: Vec<String>,
}

impl Checks {
    fn eq<T: std::fmt::Debug + PartialEq>(&mut self, label: &str, got: T, want: T) {
        if got != want {
            self.failed
                .push(format!("{label}\n    got:  {got:?}\n    want: {want:?}"));
        }
    }

    #[track_caller]
    fn done(self, graph: &Graph) {
        assert!(
            self.failed.is_empty(),
            "{} mismatches:\n{}\n{}",
            self.failed.len(),
            self.failed.join("\n"),
            graph.report()
        );
    }
}

fn metadata_of(edge: &super::support::EdgeRow) -> String {
    format!(
        "{} {}",
        edge.resolved_by().unwrap_or("-"),
        edge.confidence().map_or("-".to_string(), |c| c.to_string())
    )
}

// ----- go-asserted-locals (#2478) ------------------------------------------

/// Upstream `go-asserted-locals.test.ts`'s `FILES`: `store/use.go` is
/// written with CRLF line ends.
const ASSERTED: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module example.com/app

go 1.22
"#,
    ),
    (
        "alpha/alpha.go",
        r#"package alpha

type Store interface {
	Fetch(key string) string
}

type sink struct{}

func (s *sink) Fetch(key string) string { return "" }

func (s *sink) Flush() error { return nil }

func (s *sink) Read(p []byte) (int, error) { return 0, nil }

func (s *sink) Error() string { return "" }

func (s *sink) Len() int { return 0 }

func (s *sink) Start() {}

type Ctx struct{}

func (c *Ctx) Done() <-chan struct{} { return nil }

type BufFlusher struct{}

func (b *BufFlusher) Flush() error { return nil }
"#,
    ),
    (
        "storage/storage.go",
        r#"package storage

type Store interface {
	Fetch(key string) string
}

type Base struct{}

func (b *Base) Flush() error { return nil }
"#,
    ),
    (
        "store/store.go",
        r#"package store

import (
	"context"

	"example.com/app/storage"
)

type Reader interface {
	Read(p []byte) (int, error)
}

type ReadCloser interface {
	Reader
	Close() error
}

type Job struct{}

func (j *Job) Start() {}

type Wrapper struct {
	*storage.Base
	job *Job
}

type List[T any] struct{}

func (l *List[T]) Len() int { return 0 }

type Ctx = context.Context

type Keeper = storage.Store
"#,
    ),
    (
        "store/use.go",
        r#"package store

import (
	"net/http"

	"example.com/app/storage"
)

type sink struct{}

func (s *sink) Flush() error { return nil }

func (s *sink) Fetch(key string) string { return "" }

func (s *sink) Read(p []byte) (int, error) { return 0, nil }

func (s *sink) Error() string { return "" }

func (s *sink) Drain() {}

func register(fn any) {}

func lookup(key string) any { return nil }

func Flusher(w http.ResponseWriter) {
	if flusher, ok := w.(http.Flusher); ok {
		flusher.Flush()
	}
}

func Promoted(v any) {
	wr := v.(*Wrapper)
	wr.Flush()
}

func Embedded(v any, p []byte) {
	rc, ok := v.(ReadCloser)
	if ok {
		rc.Read(p)
	}
}

func Qualified(v any) string {
	var st, _ = v.(storage.Store)
	return st.Fetch("k")
}

func Aliased(v any) string {
	k := v.(Keeper)
	return k.Fetch("k")
}

func Generic(v any) int {
	l := v.(*List[int])
	return l.Len()
}

func Quoted() string {
	s, _ := lookup(")").(storage.Store)
	return s.Fetch("k")
}

func Outside(v any) {
	c := v.(Ctx)
	c.Done()
	if err, ok := v.(error); ok {
		err.Error()
	}
}

func Unseen(v any) {
	d, _ := v.(interface{ Drain() })
	d.Drain()
	type drainer interface{ Drain() }
	if dr, ok := v.(drainer); ok {
		dr.Drain()
	}
}

func Named(v any) string {
	if parser, ok := v.(storage.Store); ok {
		return parser.Fetch("k")
	}
	return ""
}

func Chain(v any) {
	wr := v.(*Wrapper)
	wr.job.Start()
}

func Values(v any, w http.ResponseWriter) {
	st := v.(storage.Store)
	register(st.Fetch)
	f := w.(http.Flusher)
	register(f.Flush)
}

func Assigned(v any) string {
	var st storage.Store
	st = v.(*sink)
	return st.Fetch("k")
}

func Scoped(w http.ResponseWriter, sinks []*sink) {
	if f, ok := w.(http.Flusher); ok {
		f.Flush()
	}
	for _, f := range sinks {
		f.Drain()
	}
}

func Shadowed(v any) string {
	s, ok := v.(storage.Store)
	if !ok {
		s := &sink{}
		return s.Fetch("fallback")
	}
	return s.Fetch("k")
}

func Commented(s *sink) {
	// s, ok := v.(http.Flusher)
	s.Drain()
}

func Switched(v any) {
	switch x := v.(type) {
	case *sink:
		x.Drain()
	}
}
"#,
    ),
    (
        "dot/dot.go",
        r#"package dot

import . "example.com/app/storage"

func Get(v any) string {
	s := v.(Store)
	return s.Fetch("k")
}
"#,
    ),
];

/// `<source line> -> <file>::<qualified name>` of every `kind` edge the
/// function `name` in `file` has to a function or method, sorted (upstream
/// `links`).
fn asserted_links(graph: &Graph, file: &str, name: &str, kind: &str) -> Vec<String> {
    let lines: Vec<&str> = source_of(ASSERTED, file).split('\n').collect();
    let from = graph
        .nodes
        .iter()
        .find(|n| n.file_path == file && n.qualified_name == name && n.kind == "function")
        .unwrap_or_else(|| panic!("{name} in {file}"));
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| e.source == from.id && e.kind == kind)
        .filter_map(|e| Some((e, graph.node(&e.target)?)))
        .filter(|(_, t)| matches!(t.kind.as_str(), "method" | "function"))
        .map(|(e, t)| {
            let line = lines[usize::try_from(e.line.unwrap_or(1) - 1).unwrap()].trim();
            format!("{line} -> {}::{}", t.file_path, t.qualified_name)
        })
        .collect();
    out.sort();
    out
}

/// Upstream "Go locals bound from a type assertion have the asserted type".
#[test]
fn pr2478_go_locals_bound_from_a_type_assertion_have_the_asserted_type() {
    let files: Vec<(&str, String)> = ASSERTED
        .iter()
        .map(|(path, source)| {
            let source = if *path == "store/use.go" {
                source.replace('\n', "\r\n")
            } else {
                source.to_string()
            };
            (*path, source)
        })
        .collect();
    let refs: Vec<(&str, &str)> = files.iter().map(|(p, s)| (*p, s.as_str())).collect();
    let project = index(&refs);
    let graph = project.graph();
    let links = |name: &str| asserted_links(graph, "store/use.go", name, "calls");
    let mut c = Checks::default();
    // An asserted type from outside the project links nothing.
    c.eq("Flusher", links("Flusher"), vec![]);
    c.eq(
        "Promoted",
        links("Promoted"),
        vec!["wr.Flush() -> storage/storage.go::Base::Flush".to_string()],
    );
    c.eq(
        "Embedded",
        links("Embedded"),
        vec!["rc.Read(p) -> store/store.go::Reader::Read".to_string()],
    );
    c.eq(
        "Qualified",
        links("Qualified"),
        vec!["return st.Fetch(\"k\") -> storage/storage.go::Store::Fetch".to_string()],
    );
    c.eq(
        "Generic",
        links("Generic"),
        vec!["return l.Len() -> store/store.go::List::Len".to_string()],
    );
    c.eq(
        "Quoted",
        links("Quoted"),
        vec![
            "return s.Fetch(\"k\") -> storage/storage.go::Store::Fetch".to_string(),
            "s, _ := lookup(\")\").(storage.Store) -> store/use.go::lookup".to_string(),
        ],
    );
    c.eq(
        "Aliased",
        links("Aliased"),
        vec!["return k.Fetch(\"k\") -> storage/storage.go::Store::Fetch".to_string()],
    );
    c.eq(
        "dot Get",
        asserted_links(graph, "dot/dot.go", "Get", "calls"),
        vec!["return s.Fetch(\"k\") -> storage/storage.go::Store::Fetch".to_string()],
    );
    c.eq("Outside", links("Outside"), vec![]);
    // A type literal, or a type declared in a function, leaves the call to
    // name matching, which upstream answers with the project's one `Drain`
    // and the port only for a receiver sharing a word with its owner
    // (KNOWN_DIFFS "Receiver words", KEEP-RUST): neither `d` nor `dr` does.
    // `pr2478_a_go_receiver_the_assertion_reader_cannot_type_is_left_to_name_matching`
    // names them after the owner.
    c.eq("Unseen", links("Unseen"), vec![]);
    c.eq(
        "Named",
        links("Named"),
        vec!["return parser.Fetch(\"k\") -> storage/storage.go::Store::Fetch".to_string()],
    );
    c.eq(
        "Chain",
        links("Chain"),
        vec!["wr.job.Start() -> store/store.go::Job::Start".to_string()],
    );
    c.eq(
        "Values",
        asserted_links(graph, "store/use.go", "Values", "references"),
        vec!["register(st.Fetch) -> storage/storage.go::Store::Fetch".to_string()],
    );
    c.eq(
        "Assigned",
        links("Assigned"),
        vec!["return st.Fetch(\"k\") -> storage/storage.go::Store::Fetch".to_string()],
    );
    // The loop's `f` is no `http.Flusher`; upstream's name matching then
    // takes the one `Drain`, the port's receiver words none (KEEP-RUST).
    c.eq("Scoped", links("Scoped"), vec![]);
    c.eq(
        "Shadowed",
        links("Shadowed"),
        vec![
            "return s.Fetch(\"fallback\") -> store/use.go::sink::Fetch".to_string(),
            "return s.Fetch(\"k\") -> storage/storage.go::Store::Fetch".to_string(),
        ],
    );
    c.eq(
        "Commented",
        links("Commented"),
        vec!["s.Drain() -> store/use.go::sink::Drain".to_string()],
    );
    // A type switch's variable is not read: name matching as before, which
    // the port's receiver words leave unlinked for `x` (KEEP-RUST).
    c.eq("Switched", links("Switched"), vec![]);
    // No namesake in another package or a same-file type is linked, but by
    // a heuristic.
    let decoys: Vec<_> = graph
        .nodes
        .iter()
        .filter(|n| n.kind == "method")
        .filter(|n| {
            n.file_path == "alpha/alpha.go"
                || n.file_path == "store/use.go"
                    && ["sink::Flush", "sink::Read", "sink::Error"]
                        .contains(&n.qualified_name.as_str())
        })
        .collect();
    c.eq("decoys", decoys.len(), 12);
    for decoy in decoys {
        let incoming: Vec<String> = graph
            .edges
            .iter()
            .filter(|e| e.target == decoy.id)
            .filter(|e| matches!(e.kind.as_str(), "calls" | "references"))
            .filter(|e| e.provenance.as_deref() != Some("heuristic"))
            .map(|e| graph.describe_edge(e))
            .collect();
        c.eq(&format!("decoy {}", decoy.qualified_name), incoming, vec![]);
    }
    c.done(graph);
}

/// The port's half of upstream's "leaves a call through a type literal or a
/// type declared in a function to name matching" and "reads the binding in
/// scope at the call": with each receiver named after the owner type, which
/// the port's name matching needs (KEEP-RUST receiver words), a type literal
/// and an `if` header's binding that has ended leave the call to name
/// matching, which links the one `Drain`; an asserted outside type links
/// nothing.
#[test]
fn pr2478_a_go_receiver_the_assertion_reader_cannot_type_is_left_to_name_matching() {
    let project = Project::new()
        .file("go.mod", "module example.com/app\n\ngo 1.22\n")
        .file(
            "store/sink.go",
            "package store\n\ntype sink struct{}\n\nfunc (s *sink) Drain() {}\n",
        )
        .file(
            "store/use.go",
            "package store\n\nimport \"net/http\"\n\nfunc UnseenSink(v any) {\n\tsink, _ := v.(interface{ Drain() })\n\tsink.Drain()\n}\n\nfunc ScopedSink(w http.ResponseWriter, sinks []*sink) {\n\tif sink, ok := w.(http.Flusher); ok {\n\t\tsink.Flush()\n\t}\n\tfor _, sink := range sinks {\n\t\tsink.Drain()\n\t}\n}\n",
        )
        .index();
    let graph = project.graph();
    let targets = |name: &str| -> Vec<String> {
        let from = graph
            .nodes
            .iter()
            .find(|n| n.kind == "function" && n.name == name)
            .expect("function");
        let mut out: Vec<String> = graph
            .edges
            .iter()
            .filter(|e| e.source == from.id && e.kind == "calls")
            .filter_map(|e| Some((e.line?, graph.node(&e.target)?)))
            .map(|(line, t)| format!("{line} {}", t.qualified_name))
            .collect();
        out.sort();
        out
    };
    assert_eq!(
        targets("UnseenSink"),
        ["7 sink::Drain"],
        "{}",
        graph.report()
    );
    assert_eq!(
        targets("ScopedSink"),
        ["15 sink::Drain"],
        "{}",
        graph.report()
    );
}

/// A method value taken through a local bound from a type assertion and
/// named like a standard-library package is the asserted type's method, not
/// a reference into that package: only the assertion lets it past the
/// package list, a method value being no call (upstream #2478's exemption).
#[test]
fn pr2478_a_method_value_through_an_asserted_local_named_like_a_standard_package() {
    let project = Project::new()
        .file("go.mod", "module example.com/app\n\ngo 1.22\n")
        .file(
            "storage/storage.go",
            "package storage\n\ntype Store interface {\n\tFetch(key string) string\n}\n",
        )
        .file(
            "use/use.go",
            "package use\n\nimport \"example.com/app/storage\"\n\nfunc register(fn any) {}\n\nfunc Values(v any) {\n\tparser, _ := v.(storage.Store)\n\tregister(parser.Fetch)\n}\n",
        )
        .index();
    let graph = project.graph();
    let values = graph
        .nodes
        .iter()
        .find(|n| n.kind == "function" && n.name == "Values")
        .expect("Values");
    let references: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| e.source == values.id && e.kind == "references")
        .filter_map(|e| graph.node(&e.target))
        .map(|t| t.qualified_name.clone())
        .collect();
    assert!(
        references.contains(&"Store::Fetch".to_string()),
        "{}",
        graph.report()
    );
}

// ----- go-stdlib-named-locals (#2489) ---------------------------------------

/// Upstream `go-stdlib-named-locals.test.ts`'s `files`.
const STD_LOCALS: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module example.com/app

go 1.22
"#,
    ),
    (
        "gin/context.go",
        r#"package gin

type Context struct{}

func (c *Context) AbortWithError(code int, err error) error { return err }

func (c *Context) Next() {}

type Engine struct{}

func New() *Engine { return &Engine{} }

func (engine *Engine) Use(middleware func(*Context)) {}
"#,
    ),
    (
        "gin/middleware_test.go",
        r#"package gin

import (
	"errors"
	"net/http"
	"testing"
)

func TestMiddlewareFailHandlersChain(t *testing.T) {
	router := New()
	router.Use(func(context *Context) {
		context.AbortWithError(http.StatusInternalServerError, errors.New("foo"))
	})
	router.Use(func(context *Context) {
		context.Next()
	})
}
"#,
    ),
    (
        "security/context.go",
        r#"package security

type Context interface {
	IsAuthenticated() bool
}
"#,
    ),
    (
        "secret/context.go",
        r#"package secret

type SecurityContext struct{ secret string }

func NewSecurityContext(secret string, store any) *SecurityContext {
	return &SecurityContext{secret: secret}
}

func (s *SecurityContext) IsAuthenticated() bool { return s.secret != "" }
"#,
    ),
    (
        "local/context.go",
        r#"package local

type SecurityContext struct{ user string }

func (s *SecurityContext) IsAuthenticated() bool { return s.user != "" }
"#,
    ),
    (
        "secret/context_test.go",
        r#"package secret

import "testing"

func TestIsAuthenticated(t *testing.T) {
	context := NewSecurityContext("", nil)
	if context.IsAuthenticated() {
		t.Fail()
	}
}
"#,
    ),
    (
        "textutil/types.go",
        r#"package textutil

type Scanner struct{}

func (s *Scanner) Scan() bool { return false }

func (s *Scanner) Text() string { return "" }

type URL struct{}

func (u *URL) Hostname() string { return "" }

type Context struct{}

func (c *Context) JSON(code int, obj any) {}
"#,
    ),
    (
        "textutil/read.go",
        r#"package textutil

import (
	"bufio"
	"io"
	"net/url"

	"github.com/gin-gonic/gin"
)

func FirstLine(r io.Reader) string {
	scanner := bufio.NewScanner(r)
	if scanner.Scan() {
		return scanner.Text()
	}
	return ""
}

func Host(raw string) string {
	url, err := url.Parse(raw)
	if err != nil {
		return ""
	}
	return url.Hostname()
}

func Handle(context *gin.Context) {
	context.JSON(200, nil)
}
"#,
    ),
    (
        "models/user.go",
        r#"package models

type User struct{ Name string }

func (u *User) Validate() error { return nil }
"#,
    ),
    (
        "legacy/user.go",
        r#"package legacy

type User struct{}

func (u *User) Validate() error { return nil }

func (u *User) Name() string { return "" }
"#,
    ),
    (
        "api/users.go",
        r#"package api

import (
	"context"
	"strings"

	"example.com/app/models"
)

func Save(user *models.User) error {
	return user.Validate()
}

func Label(user *models.User) string {
	name := user.Name
	return name
}

// Named like the standard library's functions.
func Background() {}

func TrimSpace(s string) string { return s }

func Run() string {
	ctx := context.Background()
	_ = ctx
	return strings.TrimSpace(" x ")
}
"#,
    ),
    (
        "lib/log/log.go",
        r#"package log

type Logger struct{}

func G(ctx any) *Logger { return &Logger{} }

func (l *Logger) Errorf(format string, v ...any) {}

func Errorf(format string, v ...any) {}
"#,
    ),
    (
        "quota/util.go",
        r#"package quota

import (
	"context"

	"example.com/app/lib/log"
)

func Refresh(ctx context.Context) {
	log := log.G(ctx)
	log.Errorf("refresh quota: %v", ctx)
}
"#,
    ),
    (
        "wait/wait.go",
        r#"package wait

type channelContext struct{ stopCh <-chan struct{} }

func (c channelContext) Done() <-chan struct{} { return c.stopCh }
"#,
    ),
    (
        "apiserver/hooks.go",
        r#"package apiserver

import "context"

type PostStartHookContext struct {
	context.Context
	LoopbackClientConfig string
}

func AddPostStartHook(name string, hook func(context PostStartHookContext) error) {}

func register() {
	AddPostStartHook("start-informers", func(context PostStartHookContext) error {
		<-context.Done()
		return nil
	})
}
"#,
    ),
    (
        "printers/printers.go",
        r#"package printers

type ResourcePrinter interface {
	PrintObj(obj any) error
}

type HumanReadablePrinter struct{}

func (h *HumanReadablePrinter) PrintObj(obj any) error { return nil }

type JSONPrinter struct{}

func (p *JSONPrinter) PrintObj(obj any) error { return nil }

func NewTablePrinter() ResourcePrinter { return &HumanReadablePrinter{} }
"#,
    ),
    (
        "printers/tableprinter_test.go",
        r#"package printers

import "testing"

func TestPrintTable(t *testing.T) {
	printer := NewTablePrinter()
	_ = printer.PrintObj(nil)
}
"#,
    ),
    (
        "kubeadm/output/output.go",
        r#"package output

type Printer interface {
	PrintObj(obj any) error
}
"#,
    ),
    (
        "etcdutl/printer.go",
        r#"package etcdutl

type printer interface {
	DBHashKV(hash uint32)
}

type simplePrinter struct{}

func (s *simplePrinter) DBHashKV(hash uint32) {}

type jsonPrinter struct{}

func (j *jsonPrinter) DBHashKV(hash uint32) {}

func initPrinterFromCmd(format string) printer {
	if format == "json" {
		return &jsonPrinter{}
	}
	return &simplePrinter{}
}

func hashKVCommandFunc(format string) {
	printer := initPrinterFromCmd(format)
	printer.DBHashKV(1)
}
"#,
    ),
    (
        "traceutil/trace.go",
        r#"package traceutil

type Trace struct{}

func Get(ctx any) *Trace { return &Trace{} }

func (t *Trace) Step(msg string) {}
"#,
    ),
    (
        "otherutil/trace.go",
        r#"package otherutil

type Trace struct{}

func (t *Trace) Step(msg string) {}
"#,
    ),
    (
        "txn/range.go",
        r#"package txn

import "example.com/app/traceutil"

func executeRange(ctx any) {
	trace := traceutil.Get(ctx)
	trace.Step("range")
}
"#,
    ),
    (
        "transport/tls.go",
        r#"package transport

type TLSInfo struct{ CAFile string }

func (info TLSInfo) ClientConfig() string { return info.CAFile }
"#,
    ),
    (
        "etcdmain/grpc_proxy.go",
        r#"package etcdmain

import "example.com/app/transport"

func newTLS(ca string) *transport.TLSInfo { return &transport.TLSInfo{CAFile: ca} }

func newClientCfg(ca string) string {
	tls := newTLS(ca)
	return tls.ClientConfig()
}
"#,
    ),
    (
        "plugins/plugins.go",
        r#"package plugins

type Plugin interface {
	Name() string
}

type volumePlugin struct{}

func (v *volumePlugin) Name() string { return "volume" }

func (v *volumePlugin) CanSupportAttach() bool { return true }

func names(all []Plugin) []string {
	var out []string
	for _, plugin := range all {
		out = append(out, plugin.Name())
	}
	return out
}

func attachable(all []*volumePlugin) int {
	n := 0
	for _, plugin := range all {
		if plugin.CanSupportAttach() {
			n++
		}
	}
	return n
}
"#,
    ),
];

/// `file:qualifiedName` of what the edges but `contains` on the line of
/// `file` holding `snippet` reach (upstream `reachedAt`).
fn reached_at(
    graph: &Graph,
    files: &[(&str, &str)],
    file: &str,
    snippet: &str,
    show: impl Fn(&super::support::EdgeRow, &super::support::NodeRow) -> String,
) -> Vec<String> {
    let line = line_of(files, file, snippet);
    graph
        .edges
        .iter()
        .filter(|e| e.kind != "contains" && e.line == Some(line))
        .filter(|e| graph.node(&e.source).is_some_and(|s| s.file_path == file))
        .filter_map(|e| Some((e, graph.node(&e.target)?)))
        .map(|(e, t)| show(e, t))
        .collect()
}

fn file_qn(_: &super::support::EdgeRow, t: &super::support::NodeRow) -> String {
    format!("{}:{}", t.file_path, t.qualified_name)
}

/// Upstream "a Go parameter or local named like a standard-library package".
#[test]
fn pr2489_a_go_parameter_or_local_named_like_a_standard_library_package() {
    let project = index(STD_LOCALS);
    let graph = project.graph();
    let at = |file: &str, snippet: &str| reached_at(graph, STD_LOCALS, file, snippet, file_qn);
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let mut c = Checks::default();
    c.eq(
        "context.AbortWithError",
        at("gin/middleware_test.go", "context.AbortWithError("),
        s(&["gin/context.go:Context::AbortWithError"]),
    );
    c.eq(
        "context.Next",
        at("gin/middleware_test.go", "context.Next()"),
        s(&["gin/context.go:Context::Next"]),
    );
    c.eq(
        "user.Validate",
        at("api/users.go", "user.Validate()"),
        s(&["models/user.go:User::Validate"]),
    );
    c.eq(
        "hook context.Done",
        at("apiserver/hooks.go", "context.Done()"),
        vec![],
    );
    c.eq(
        "context.IsAuthenticated",
        at("secret/context_test.go", "context.IsAuthenticated()"),
        s(&["secret/context.go:SecurityContext::IsAuthenticated"]),
    );
    c.eq(
        "trace.Step",
        at("txn/range.go", "trace.Step("),
        s(&["traceutil/trace.go:Trace::Step"]),
    );
    c.eq(
        "log.Errorf",
        at("quota/util.go", "log.Errorf("),
        s(&["lib/log/log.go:Logger::Errorf"]),
    );
    c.eq(
        "tls.ClientConfig",
        at("etcdmain/grpc_proxy.go", "tls.ClientConfig()"),
        s(&["transport/tls.go:TLSInfo::ClientConfig"]),
    );
    c.eq(
        "printer.DBHashKV",
        at("etcdutl/printer.go", "printer.DBHashKV(1)"),
        s(&["etcdutl/printer.go:printer::DBHashKV"]),
    );
    c.eq(
        "printer.PrintObj",
        at("printers/tableprinter_test.go", "printer.PrintObj(nil)"),
        vec![],
    );
    c.eq(
        "plugin.Name",
        at("plugins/plugins.go", "plugin.Name()"),
        vec![],
    );
    c.eq(
        "plugin.CanSupportAttach",
        at("plugins/plugins.go", "plugin.CanSupportAttach()"),
        s(&["plugins/plugins.go:volumePlugin::CanSupportAttach"]),
    );
    c.eq(
        "scanner.Scan",
        at("textutil/read.go", "if scanner.Scan()"),
        vec![],
    );
    c.eq(
        "scanner.Text",
        at("textutil/read.go", "return scanner.Text()"),
        vec![],
    );
    c.eq(
        "url.Hostname",
        at("textutil/read.go", "url.Hostname()"),
        vec![],
    );
    c.eq(
        "context.JSON",
        at("textutil/read.go", "context.JSON("),
        vec![],
    );
    c.eq("user.Name", at("api/users.go", "name := user.Name"), vec![]);
    c.eq(
        "context.Background",
        at("api/users.go", "context.Background()"),
        vec![],
    );
    c.eq(
        "strings.TrimSpace",
        at("api/users.go", "strings.TrimSpace("),
        vec![],
    );
    c.eq(
        "url.Parse",
        at("textutil/read.go", "url.Parse(raw)"),
        vec![],
    );
    c.done(graph);
}

/// Upstream "is read from the file as a sync leaves it": the call keeps its
/// line and column, and a stale reading would still see the parameter.
#[test]
fn pr2489_a_go_stdlib_named_parameter_is_read_from_the_file_a_sync_leaves() {
    let context_go = source_of(STD_LOCALS, "gin/context.go");
    let handler = |param: &str| {
        format!("package gin\n\nfunc handler({param} *Context) {{\n\tcontext.Next()\n}}\n")
    };
    let mut project = Project::new()
        .file("go.mod", "module example.com/app\n\ngo 1.22\n")
        .file("gin/context.go", context_go)
        .file("gin/handler.go", &handler("context"))
        .index();
    let nexts = |graph: &Graph| -> Vec<String> {
        graph
            .edges
            .iter()
            .filter(|e| e.line == Some(4))
            .filter(|e| {
                graph
                    .node(&e.source)
                    .is_some_and(|s| s.file_path == "gin/handler.go")
            })
            .filter_map(|e| graph.node(&e.target))
            .map(|t| t.qualified_name.clone())
            .collect()
    };
    assert_eq!(
        nexts(project.graph()),
        ["Context::Next"],
        "{}",
        project.graph().report()
    );
    project.write("gin/handler.go", &handler("c"));
    assert!(nexts(project.sync()).is_empty());
}

// ----- a standard-library-named local from a function's outside result -----

/// Locals named `log` whose values functions of the project hand out: one
/// returning an outside type (`*zap.SugaredLogger`, `(*zap.Logger, error)`),
/// a predeclared one, or the project's own types. `adapter` holds the
/// project's one `Info` and `Drain` methods.
const STD_LOCAL_SOURCES: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module example.com/app

go 1.22
"#,
    ),
    (
        "adapter/adapter.go",
        r#"package adapter

type sdkLogger struct{}

func (l sdkLogger) Info(args ...any) {}

type Sink struct{}

func (s *Sink) Drain() {}
"#,
    ),
    (
        "global/global.go",
        r#"package global

import (
	"go.uber.org/zap"

	"example.com/app/adapter"
)

type Logger struct{}

func (l *Logger) Warn(msg string) {}

func GetSlogger() *zap.SugaredLogger { return nil }

func Open() (*zap.Logger, error) { return nil, nil }

func Level() string { return "" }

func GetLogger() *Logger { return nil }

func Pair() (error, *Logger) { return nil, nil }

func GetSink() *adapter.Sink { return nil }
"#,
    ),
    (
        "cmd/web.go",
        r#"package cmd

import (
	"go.uber.org/zap"

	"example.com/app/global"
)

func newZap() *zap.Logger { return nil }

func stop() {
	log := global.GetSlogger()
	log.Info("stopped")
}

func open() {
	log, err := global.Open()
	if err != nil {
		return
	}
	log.Info("opened")
}

func level() {
	log := global.Level()
	log.Info("level")
}

func local() {
	log := newZap()
	log.Info("local")
}

func warn() {
	log := global.GetLogger()
	log.Warn("w")
}

func pair() {
	_, log := global.Pair()
	log.Warn("p")
}

func drain() {
	log := global.GetSink()
	log.Drain()
}
"#,
    ),
];

/// A local named like a standard-library package whose value comes from a
/// function of the project whose declared result is an outside or a
/// predeclared type has none of the project's methods: no `log.Info(…)`
/// reaches the project's one `Info`. A result of the project's own type
/// still calls its package's method (0.8) or the project's one method of the
/// name (0.7), and a later name of the declaration is not read by the first
/// result.
#[test]
fn pr2489_a_go_stdlib_named_local_from_a_function_returning_an_outside_type_calls_no_project_method()
 {
    let project = index(STD_LOCAL_SOURCES);
    let graph = project.graph();
    let at = |snippet: &str| {
        reached_at(graph, STD_LOCAL_SOURCES, "cmd/web.go", snippet, |e, t| {
            format!("{}:{} {}", t.file_path, t.qualified_name, metadata_of(e))
        })
    };
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let mut c = Checks::default();
    c.eq("stop", at("log.Info(\"stopped\")"), vec![]);
    c.eq("open", at("log.Info(\"opened\")"), vec![]);
    c.eq("level", at("log.Info(\"level\")"), vec![]);
    c.eq("local", at("log.Info(\"local\")"), vec![]);
    c.eq(
        "warn",
        at("log.Warn(\"w\")"),
        s(&["global/global.go:Logger::Warn instance-method 0.8"]),
    );
    c.eq(
        "pair",
        at("log.Warn(\"p\")"),
        s(&["global/global.go:Logger::Warn instance-method 0.8"]),
    );
    c.eq(
        "drain",
        at("log.Drain()"),
        s(&["adapter/adapter.go:Sink::Drain instance-method 0.7"]),
    );
    c.done(graph);
}

// ----- the same local declared by a `var` spec or a generic call ----------

/// Locals named `log` declared by a `var` spec, at the top of the file, in
/// a function and in a `var ( … )` group, and by `:=` and `var` from a
/// generic function's instance, each taking its value from a function whose
/// declared result is an outside or a predeclared type, or from a function
/// of a package from outside the project. `adapter` holds the project's one
/// `Info` and `Warn` methods.
const STD_VAR_SOURCES: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module example.com/app

go 1.22
"#,
    ),
    (
        "adapter/adapter.go",
        r#"package adapter

type sdkLogger struct{}

func (l sdkLogger) Info(args ...any) {}
"#,
    ),
    (
        "global/global.go",
        r#"package global

import "go.uber.org/zap"

type Logger struct{}

func (l *Logger) Warn(msg string) {}

func GetSlogger() *zap.SugaredLogger { return nil }

func Level() string { return "" }

func Get[T any]() *zap.SugaredLogger { return nil }

func GetLogger() *Logger { return nil }
"#,
    ),
    (
        "cmd/vars.go",
        r#"package cmd

import (
	"go.uber.org/zap"

	"example.com/app/global"
)

var log = global.GetSlogger()

func top() {
	log.Info("top")
}

func inside() {
	var log = global.GetSlogger()
	log.Info("inside")
}

func grouped() {
	var (
		log = global.Level()
	)
	log.Info("grouped")
}

func outside() {
	var log = zap.NewExample()
	log.Info("outside")
}

func generic() {
	log := global.Get[int]()
	log.Info("generic")
}

func genericVar() {
	var log = global.Get[int]()
	log.Info("generic var")
}

func own() {
	var log = global.GetLogger()
	log.Warn("own")
}
"#,
    ),
];

/// The judgment a `:=` gets, for a `var` spec's value and a generic
/// function's instance: a function of the project declared to return an
/// outside or a predeclared type first, or a function of a package from
/// outside the project, hands out none of the project's methods, so no
/// `log.Info(…)` reaches the project's one `Info`. A `var` spec whose
/// function returns the project's own type still calls the project's one
/// method of the name (0.7).
#[test]
fn a_go_stdlib_named_local_declared_by_a_var_spec_or_from_a_generic_instance_reads_its_source() {
    let project = index(STD_VAR_SOURCES);
    let graph = project.graph();
    let at = |snippet: &str| {
        reached_at(graph, STD_VAR_SOURCES, "cmd/vars.go", snippet, |e, t| {
            format!("{}:{} {}", t.file_path, t.qualified_name, metadata_of(e))
        })
    };
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let mut c = Checks::default();
    c.eq("top", at("log.Info(\"top\")"), vec![]);
    c.eq("inside", at("log.Info(\"inside\")"), vec![]);
    c.eq("grouped", at("log.Info(\"grouped\")"), vec![]);
    c.eq("outside", at("log.Info(\"outside\")"), vec![]);
    c.eq("generic", at("log.Info(\"generic\")"), vec![]);
    c.eq("genericVar", at("log.Info(\"generic var\")"), vec![]);
    c.eq(
        "own",
        at("log.Warn(\"own\")"),
        s(&["global/global.go:Logger::Warn instance-method 0.7"]),
    );
    c.done(graph);
}

// ----- go-stdlib-named-package (16f2d357) -----------------------------------

/// Upstream `go-stdlib-named-package.test.ts`'s `files`.
const STD_PACKAGE: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module example.com/app

go 1.22
"#,
    ),
    (
        "lib/errors/errors.go",
        r#"package errors

type Error struct {
	Code string
}

func New(msg string) *Error {
	return &Error{Code: msg}
}
"#,
    ),
    (
        "lib/log/log.go",
        r#"package log

func Printf(format string, args ...any) {}
"#,
    ),
    (
        "svc/project.go",
        r#"package svc

import (
	"example.com/app/lib/errors"
	"example.com/app/lib/log"
)

func Create(name string) *errors.Error {
	log.Printf("create %s", name)
	return errors.New(name)
}

func Literal() errors.Error {
	return errors.Error{Code: "x"}
}
"#,
    ),
    (
        "svc/renamed.go",
        r#"package svc

import (
	liberrors "example.com/app/lib/errors"
)

func Renamed() *liberrors.Error {
	return liberrors.New("x")
}
"#,
    ),
    (
        "svc/both.go",
        r#"package svc

import (
	stderrors "errors"

	errors "example.com/app/lib/errors"
)

func Ours() *errors.Error {
	return errors.New("x")
}

func Theirs() error {
	return stderrors.New("y")
}
"#,
    ),
    (
        "svc/std.go",
        r#"package svc

import (
	"errors"
	"log"
)

func Std() error {
	log.Printf("std")
	return errors.New("std")
}
"#,
    ),
    (
        "lib/log/v2/log.go",
        r#"package log

func Infof(format string, args ...any) {}
"#,
    ),
    (
        "svc/versioned.go",
        r#"package svc

import (
	"example.com/app/lib/log/v2"
	"github.com/acme/errors/v2"
)

func Versioned() error {
	log.Infof("versioned")
	return errors.New("outside")
}
"#,
    ),
    (
        "svc/variable.go",
        r#"package svc

type bag struct{}

func (b *bag) Len() int { return 0 }

func Variable(errors *bag) int {
	errors.New("x")
	return errors.Len()
}
"#,
    ),
];

/// `kind file:qualifiedName` of the edges but `contains` out of the nodes
/// named `name` in `file` (upstream `edgesFrom`).
fn edges_from(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let ids: Vec<&str> = graph
        .nodes
        .iter()
        .filter(|n| n.file_path == file && n.name == name)
        .map(|n| n.id.as_str())
        .collect();
    graph
        .edges
        .iter()
        .filter(|e| e.kind != "contains" && ids.contains(&e.source.as_str()))
        .filter_map(|e| Some((e, graph.node(&e.target)?)))
        .map(|(e, t)| format!("{} {}:{}", e.kind, t.file_path, t.qualified_name))
        .collect()
}

/// Upstream "Go project package named like a standard-library package".
#[test]
fn n44_a_go_project_package_named_like_a_standard_library_package() {
    let project = index(STD_PACKAGE);
    let graph = project.graph();
    let from = |file: &str, name: &str| edges_from(graph, file, name);
    let mut c = Checks::default();
    let create = from("svc/project.go", "Create");
    c.eq(
        "Create errors.New",
        create.contains(&"calls lib/errors/errors.go:New".to_string()),
        true,
    );
    c.eq(
        "Create log.Printf",
        create.contains(&"calls lib/log/log.go:Printf".to_string()),
        true,
    );
    c.eq(
        "Literal",
        from("svc/project.go", "Literal")
            .contains(&"instantiates lib/errors/errors.go:Error".to_string()),
        true,
    );
    c.eq(
        "Renamed",
        from("svc/renamed.go", "Renamed").contains(&"calls lib/errors/errors.go:New".to_string()),
        true,
    );
    c.eq(
        "Ours",
        from("svc/both.go", "Ours").contains(&"calls lib/errors/errors.go:New".to_string()),
        true,
    );
    c.eq("Theirs", from("svc/both.go", "Theirs"), vec![]);
    c.eq(
        "Versioned",
        from("svc/versioned.go", "Versioned"),
        vec!["calls lib/log/v2/log.go:Infof".to_string()],
    );
    c.eq("Std", from("svc/std.go", "Std"), vec![]);
    c.eq(
        "Variable",
        from("svc/variable.go", "Variable").contains(&"calls lib/errors/errors.go:New".to_string()),
        false,
    );
    c.done(graph);
}

// ----- go-std-method-receivers (#2664, with #2706's update) -----------------

/// Upstream `go-std-method-receivers.test.ts`'s `files`.
const STD_METHODS: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module example.com/app

go 1.22
"#,
    ),
    (
        "types/id.go",
        r#"package types

type ID uint64

func (i ID) String() string { return "" }

type URLsMap map[string][]string

func NewURLsMap() URLsMap { return URLsMap{} }

func (m URLsMap) String() string { return "" }
"#,
    ),
    (
        "runtime/error.go",
        r#"package runtime

type notRegisteredErr struct{}

func (e *notRegisteredErr) Error() string { return "" }

type ParseErr struct{}

func (e *ParseErr) Error() string { return "" }
"#,
    ),
    (
        "etcdserver/request.go",
        r#"package etcdserver

type MoveLeaderRequest struct{}

func (m *MoveLeaderRequest) String() string { return "" }
"#,
    ),
    (
        "client/watch.go",
        r#"package client

import "context"

type valCtx struct{ context.Context }

func (c *valCtx) Err() error { return nil }
"#,
    ),
    (
        "concurrency/mutex.go",
        r#"package concurrency

type Mutex struct{}

func (m *Mutex) Lock() error { return nil }

func (m *Mutex) Unlock() error { return nil }
"#,
    ),
    (
        "chunks/iterator.go",
        r#"package chunks

type Iterator interface {
	Next() bool
	Err() error
}
"#,
    ),
    (
        "index/postings.go",
        r#"package index

type StringIter interface {
	Next() bool
	Err() error
}

type symbolsIter struct{}

func (s *symbolsIter) Next() bool { return false }

func (s *symbolsIter) Err() error { return nil }
"#,
    ),
    (
        "featuregate/fgtesting/tb.go",
        r#"package fgtesting

type TB interface {
	Error(args ...any)
}
"#,
    ),
    (
        "kubelet/runtime.go",
        r#"package kubelet

type Status struct{ Code int }

type RuntimeStatus struct{}

func (r *RuntimeStatus) String() string { return "" }
"#,
    ),
    (
        "httpx/recorder.go",
        r#"package httpx

import "net/http"

type ResponseRecorder struct{}

func (r *ResponseRecorder) Header() http.Header { return nil }
"#,
    ),
    (
        "boot/srv.go",
        r#"package boot

type Srv struct{}

func (s *Srv) Start() {}
"#,
    ),
    (
        "promql/engine.go",
        r#"package promql

type Query interface {
	Exec() string
	String() string
}

func NewQuery(q string) Query { return nil }
"#,
    ),
    (
        "server/version.go",
        r#"package server

type Version struct{}

func ParseVersion(s string) (*Version, error) { return &Version{}, nil }

func (v *Version) Major() string { return "" }

func (v *Version) String() string { return "" }
"#,
    ),
    (
        "server/server.go",
        r#"package server

import (
	"context"
	"fmt"
	"net/http/httptest"
	"sync"
	"testing"
	"time"

	"example.com/app/boot"
	"example.com/app/chunks"
	"example.com/app/promql"
	"example.com/app/types"
)

type Server struct{}

func (s *Server) String() string { return "" }

func (s *Server) Describe() string { return s.String() }

func doWork() error { return nil }

func lookupLeader() fmt.Stringer { return nil }

func currentStatus() fmt.Stringer { return nil }

func newSrv() *boot.Srv { return nil }

func errorText(err error) string { return err.Error() }

func workText() string {
	err := doWork()
	return err.Error()
}

func leaderText() string {
	leaderID := lookupLeader()
	return leaderID.String()
}

func memberText(memberID types.ID) string { return memberID.String() }

func idsText(ids []types.ID) string {
	out := ""
	for _, id := range ids {
		out += id.String()
	}
	return out
}

func ctxErr(ctx context.Context) error { return ctx.Err() }

func timeoutErr() error {
	ctx, cancel := context.WithTimeout(context.Background(), time.Second)
	defer cancel()
	return ctx.Err()
}

func locked() {
	var mu sync.Mutex
	mu.Lock()
}

func iterErr(iter chunks.Iterator) error { return iter.Err() }

func report(tb testing.TB) { tb.Error("failed") }

func statusText() string {
	status := currentStatus()
	return status.String()
}

func headers() {
	recorder := httptest.NewRecorder()
	_ = recorder.Header()
}

func urls() string {
	urlsMap := types.NewURLsMap()
	return urlsMap.String()
}

func startSrv() {
	srv := newSrv()
	srv.Start()
}

func runQueries() {
	for _, tc := range []struct {
		query string
	}{{query: "up"}} {
		func() {
			var (
				query promql.Query
			)
			query = promql.NewQuery(tc.query)
			_ = query.Exec()
			_ = query.String()
		}()
	}
}

func versionText() string {
	tests := []struct {
		version string
	}{{version: "1.0"}}
	out := ""
	for _, test := range tests {
		version, _ := ParseVersion(test.version)
		out += version.Major() + version.String()
	}
	return out
}
"#,
    ),
];

/// `file::qualifiedName resolvedBy@confidence` of every method the function
/// (not method) `name` in `file` calls, sorted (upstream `calls`).
fn method_calls(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let from = graph
        .nodes
        .iter()
        .find(|n| n.file_path == file && n.name == name && n.kind != "method")
        .unwrap_or_else(|| panic!("{name} in {file}"));
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| e.source == from.id && e.kind == "calls")
        .filter_map(|e| Some((e, graph.node(&e.target)?)))
        .filter(|(_, t)| t.kind == "method")
        .map(|(e, t)| {
            format!(
                "{}::{} {}@{}",
                t.file_path,
                t.qualified_name,
                e.resolved_by().unwrap_or("-"),
                e.confidence().map_or("-".to_string(), |c| c.to_string())
            )
        })
        .collect();
    out.sort();
    out
}

/// Upstream "Go standard method names on a receiver nothing types".
#[test]
fn pr2664_go_standard_method_names_on_a_receiver_nothing_types() {
    let project = index(STD_METHODS);
    let graph = project.graph();
    let calls = |name: &str| method_calls(graph, "server/server.go", name);
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let mut c = Checks::default();
    for name in [
        "errorText",
        "workText",
        "leaderText",
        "ctxErr",
        "timeoutErr",
        "locked",
        "report",
        "headers",
        "statusText",
    ] {
        c.eq(name, calls(name), vec![]);
    }
    c.eq(
        "memberText",
        calls("memberText"),
        s(&["types/id.go::ID::String instance-method@0.9"]),
    );
    c.eq(
        "iterErr",
        calls("iterErr"),
        s(&["chunks/iterator.go::Iterator::Err instance-method@0.9"]),
    );
    c.eq(
        "idsText",
        calls("idsText"),
        s(&["types/id.go::ID::String instance-method@0.65"]),
    );
    // The version of this test #2706 left (the plan's port): upstream's
    // later #2961 types `urlsMap := types.NewURLsMap()` and `version, _ :=
    // ParseVersion(…)` by what the call returns (0.9), which is B-GO3's.
    c.eq(
        "urls",
        calls("urls"),
        s(&["types/id.go::URLsMap::String instance-method@0.65"]),
    );
    c.eq(
        "runQueries",
        calls("runQueries"),
        s(&[
            "promql/engine.go::Query::Exec instance-method@0.9",
            "promql/engine.go::Query::String instance-method@0.9",
        ]),
    );
    c.eq(
        "versionText",
        calls("versionText"),
        s(&[
            "server/version.go::Version::Major instance-method@0.8",
            "server/version.go::Version::String instance-method@0.8",
        ]),
    );
    let describe = graph
        .nodes
        .iter()
        .find(|n| n.file_path == "server/server.go" && n.qualified_name == "Server::Describe")
        .expect("Server::Describe");
    let targets: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| e.source == describe.id && e.kind == "calls")
        .filter_map(|e| graph.node(&e.target))
        .map(|t| t.qualified_name.clone())
        .collect();
    c.eq("Describe", targets, s(&["Server::String"]));
    c.eq(
        "startSrv",
        calls("startSrv")
            .iter()
            .filter(|c| c.contains("Srv::Start"))
            .count(),
        1,
    );
    c.done(graph);
}

// ----- go-package-value-receivers (#2667) -----------------------------------

/// Upstream `go-package-value-receivers.test.ts`'s `files`.
const PACKAGE_VALUES: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module example.com/app

go 1.22
"#,
    ),
    (
        "logx/logger.go",
        r#"package logx

type Logger struct{}

func New() *Logger { return &Logger{} }

func (l *Logger) Panic(msg string) {}

func (l *Logger) Info(msg string) {}
"#,
    ),
    (
        "tools/dump.go",
        r#"package tools

import "go.uber.org/zap"

var lg *zap.Logger

func dump() {
	lg.Panic("boom")
}
"#,
    ),
    (
        "tools/other.go",
        r#"package tools

func other() {
	lg.Info("other file")
}
"#,
    ),
    (
        "tools/shadow.go",
        r#"package tools

import "example.com/app/logx"

func shadow() {
	lg := logx.New()
	lg.Panic("local")
}
"#,
    ),
    (
        "discovery/kubernetes/kubernetes.go",
        r#"package kubernetes

type Role string

func (r Role) String() string { return string(r) }

const (
	RoleNode Role = "node"
	RolePod  Role = "pod"
)
"#,
    ),
    (
        "discovery/kubernetes/metrics.go",
        r#"package kubernetes

func nodeRole() string {
	return RoleNode.String()
}
"#,
    ),
    (
        "discovery/kubernetes/kind.go",
        r#"package kubernetes

type Kind int

const (
	KindA Kind = iota
	// KindB repeats KindA's type.
	KindB
	KindC
)

func (k Kind) Label() string { return "" }

func kindLabel() string {
	return KindB.Label()
}
"#,
    ),
    (
        "discovery/kubernetes/roles.go",
        r#"package kubernetes

var podRole = Role("pod")

func podRoleName() string {
	return podRole.String()
}
"#,
    ),
    (
        "discovery/aws/aws.go",
        r#"package aws

type Role string

func (r Role) String() string { return string(r) }
"#,
    ),
    (
        "tags/tag.go",
        r#"package tags

type Tag struct{}

func (t Tag) Label() string { return "" }
"#,
    ),
    (
        "registry/registry.go",
        r#"package registry

type Registry struct{}

func (r *Registry) Register(name string) {}

var defaultRegistry = &Registry{}

func register() {
	defaultRegistry.Register("x")
}
"#,
    ),
    (
        "plugins/manager.go",
        r#"package plugins

type Manager struct{}

func (m *Manager) Register(name string) {}
"#,
    ),
    (
        "buffers/buffers.go",
        r#"package buffers

import (
	"bytes"
	"io"
)

var buf = bytes.NewBuffer(nil)

func flush(w io.Writer) {
	buf.WriteTo(w)
}
"#,
    ),
    (
        "sinks/sink.go",
        r#"package sinks

import "io"

type Sink struct{}

func (s *Sink) WriteTo(w io.Writer) (int64, error) { return 0, nil }
"#,
    ),
    (
        "parsers/parser.go",
        r#"package parsers

type Parser struct{}

func NewParser() *Parser { return &Parser{} }

func (p *Parser) ParseExpr(s string) {}
"#,
    ),
    (
        "codecs/codec.go",
        r#"package codecs

type Encoder interface {
	Encode() string
}

type Serializer interface {
	Encoder
}

type Codec Serializer

type jsonCodec struct{}

func (jsonCodec) Encode() string { return "" }

var JSONCodec Codec = jsonCodec{}

func encode() string {
	return JSONCodec.Encode()
}
"#,
    ),
    (
        "parsers/use.go",
        r#"package parsers

var testParser = NewParser()

func parse() {
	testParser.ParseExpr("x")
}
"#,
    ),
];

/// Upstream "Go calls through a package-level variable or constant".
#[test]
fn pr2667_go_calls_through_a_package_level_variable_or_constant() {
    let project = index(PACKAGE_VALUES);
    let graph = project.graph();
    let calls = |file: &str, name: &str| method_calls(graph, file, name);
    let mut c = Checks::default();
    c.eq("dump", calls("tools/dump.go", "dump"), vec![]);
    c.eq("other", calls("tools/other.go", "other"), vec![]);
    c.eq("flush", calls("buffers/buffers.go", "flush"), vec![]);
    for (file, name, target) in [
        (
            "discovery/kubernetes/metrics.go",
            "nodeRole",
            "discovery/kubernetes/kubernetes.go::Role::String instance-method@0.9",
        ),
        (
            "discovery/kubernetes/kind.go",
            "kindLabel",
            "discovery/kubernetes/kind.go::Kind::Label instance-method@0.9",
        ),
        (
            "registry/registry.go",
            "register",
            "registry/registry.go::Registry::Register instance-method@0.9",
        ),
        (
            "discovery/kubernetes/roles.go",
            "podRoleName",
            "discovery/kubernetes/kubernetes.go::Role::String instance-method@0.9",
        ),
    ] {
        c.eq(name, calls(file, name), vec![target.to_string()]);
    }
    let count = |file: &str, name: &str, prefix: &str| {
        calls(file, name)
            .iter()
            .filter(|c| c.starts_with(prefix))
            .count()
    };
    // `lg := logx.New()` shadows the package's `lg`; upstream's name
    // matching then takes the one `Panic`, the port's receiver words none for
    // `lg` (KEEP-RUST): `pr2667_a_go_local_named_like_a_package_value_is_the_local`
    // names the local after its type.
    c.eq(
        "shadow",
        count(
            "tools/shadow.go",
            "shadow",
            "logx/logger.go::Logger::Panic ",
        ),
        0,
    );
    c.eq(
        "parse",
        count(
            "parsers/use.go",
            "parse",
            "parsers/parser.go::Parser::ParseExpr ",
        ),
        1,
    );
    c.eq(
        "encode",
        calls("codecs/codec.go", "encode").is_empty(),
        false,
    );
    c.done(graph);
}

/// `<line> <qualified name> <resolved by> <confidence>` of each `calls`
/// edge out of the function `name`, sorted.
fn calls_of(graph: &Graph, name: &str) -> Vec<String> {
    let from = graph
        .nodes
        .iter()
        .find(|n| n.kind == "function" && n.name == name)
        .unwrap_or_else(|| panic!("{name}\n{}", graph.report()));
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| e.source == from.id && e.kind == "calls")
        .filter_map(|e| Some((e, graph.node(&e.target)?)))
        .map(|(e, t)| {
            format!(
                "{} {} {}",
                e.line.unwrap_or(0),
                t.qualified_name,
                metadata_of(e)
            )
        })
        .collect();
    out.sort();
    out
}

/// The port's half of upstream's "leaves a local of the name … as they
/// were": a local named like a package-level variable of a type from outside
/// the project is the local, which name matching then reads by its receiver
/// words (KEEP-RUST), so the call keeps its link.
#[test]
fn pr2667_a_go_local_named_like_a_package_value_is_the_local() {
    let project = Project::new()
        .file("go.mod", "module example.com/app\n\ngo 1.22\n")
        .file(
            "logx/logger.go",
            "package logx\n\ntype Logger struct{}\n\nfunc New() *Logger { return &Logger{} }\n\nfunc (l *Logger) Panic(msg string) {}\n",
        )
        .file(
            "tools/vars.go",
            "package tools\n\nimport \"go.uber.org/zap\"\n\nvar logger *zap.Logger\n",
        )
        .file(
            "tools/shadow.go",
            "package tools\n\nimport \"example.com/app/logx\"\n\nfunc shadow() {\n\tlogger := logx.New()\n\tlogger.Panic(\"local\")\n}\n\nfunc global() {\n\tlogger.Panic(\"global\")\n}\n",
        )
        .index();
    let graph = project.graph();
    let targets = |name: &str| -> Vec<String> {
        calls_of(graph, name)
            .into_iter()
            .map(|call| call.split(' ').nth(1).unwrap_or_default().to_string())
            .filter(|target| target.ends_with("::Panic"))
            .collect()
    };
    assert_eq!(targets("shadow"), ["Logger::Panic"], "{}", graph.report());
    assert!(targets("global").is_empty(), "{}", graph.report());
}

/// A package's external tests (`package tools_test`) share its directory
/// but are another package: their variable types no call of `package
/// tools`.
#[test]
fn pr2667_a_go_external_test_packages_variable_types_no_call_of_the_package() {
    let project = Project::new()
        .file("go.mod", "module example.com/app\n\ngo 1.22\n")
        .file(
            "logx/logger.go",
            "package logx\n\ntype Logger struct{}\n\nfunc (l *Logger) Panic(msg string) {}\n",
        )
        .file(
            "tools/tools_test.go",
            "package tools_test\n\nimport \"example.com/app/logx\"\n\nvar lg *logx.Logger\n",
        )
        .file(
            "tools/use.go",
            "package tools\n\nfunc use() {\n\tlg.Panic(\"x\")\n}\n",
        )
        .index();
    let graph = project.graph();
    assert!(calls_of(graph, "use").is_empty(), "{}", graph.report());
}

/// Two files of a package that declare one variable differently (build-tag
/// twins) say no type, in either order of the files; declared alike, they
/// type the call.
#[test]
fn pr2667_go_twin_declarations_of_a_package_value_agree_or_say_nothing() {
    let driver = "package drv\n\ntype linuxDriver struct{}\n\nfunc (d *linuxDriver) Open() {}\n\ntype darwinDriver struct{}\n\nfunc (d *darwinDriver) Open() {}\n";
    for (first, second) in [
        ("drv/a_linux.go", "drv/b_darwin.go"),
        ("drv/b_linux.go", "drv/a_darwin.go"),
    ] {
        for (linux, darwin, want) in [
            ("&linuxDriver{}", "&darwinDriver{}", Vec::<String>::new()),
            (
                "&linuxDriver{}",
                "&linuxDriver{}",
                vec!["4 linuxDriver::Open instance-method 0.9".to_string()],
            ),
        ] {
            let project = Project::new()
                .file("go.mod", "module example.com/app\n\ngo 1.22\n")
                .file("drv/types.go", driver)
                .file(first, &format!("package drv\n\nvar current = {linux}\n"))
                .file(second, &format!("package drv\n\nvar current = {darwin}\n"))
                .file(
                    "drv/use.go",
                    "package drv\n\nfunc use() {\n\tcurrent.Open()\n}\n",
                )
                .index();
            let graph = project.graph();
            assert_eq!(
                calls_of(graph, "use"),
                want,
                "{first} {linux} {darwin}\n{}",
                graph.report()
            );
        }
    }
}

// ----- go-declared-receiver (#2706) -----------------------------------------

/// Upstream `go-declared-receiver.test.ts`'s `files`.
const DECLARED: &[(&str, &str)] = &[
    (
        "go.mod",
        r#"module example.com/app

go 1.22
"#,
    ),
    (
        "rest/rest.go",
        r#"package rest

type Request struct{}

// Interface is what a client of the API server offers.
type Interface interface {
	Patch(pt string) *Request
	Get() *Request
}

// RESTClient is one implementation of it: a call through Interface is not a call on it.
type RESTClient struct{}

func (c *RESTClient) Patch(pt string) *Request { return &Request{} }
func (c *RESTClient) Get() *Request            { return &Request{} }
"#,
    ),
    (
        "store/store.go",
        r#"package store

type Store struct{}

func (s *Store) Put(k string)        {}
func (s *Store) Get(k string) string { return k }

// Cached gets Put and Get from the Store it embeds.
type Cached struct {
	*Store
}
"#,
    ),
    (
        "api/api.go",
        r#"package api

import "example.com/app/store"

// Alias is store.Store under another name.
type Alias = store.Store
"#,
    ),
    (
        "config/config.go",
        r#"package config

import "example.com/app/store"

type Config struct {
	Store *store.Store
}
"#,
    ),
    (
        "decoy/decoy.go",
        r#"package decoy

import "net/http"

type Decoy struct{}

func New() *Decoy { return &Decoy{} }

func (d *Decoy) Put(k string)        {}
func (d *Decoy) Get(k string) string { return k }

// Like gin's own ResponseWriter.
type ResponseWriter interface {
	Header() http.Header
	Write(b []byte) (int, error)
}

type responseWriter struct{}

func (w *responseWriter) Header() http.Header         { return nil }
func (w *responseWriter) Write(b []byte) (int, error) { return len(b), nil }

// Like harbor's jobservice worker.
type Worker struct{}

func (w *Worker) WithContext(ctx interface{}) *Worker { return w }

// Like apimachinery's clock.
type Clock struct{}

func (c *Clock) Now() int64 { return 0 }

// A struct named like the handlers package's alias of context.Context.
type Ctx struct{}

func (c *Ctx) Done() <-chan struct{} { return nil }

// An HTTP client of the project's own.
type Client struct{}

func (c *Client) Do(req *http.Request) error { return nil }

// A request of the project's own, whose URL has a Query.
type Request struct {
	URL *Location
}

type Location struct{}

func (l *Location) Query() string { return "" }
"#,
    ),
    (
        "handlers/handlers.go",
        r#"package handlers

import (
	"context"
	"net/http"

	"example.com/app/api"
	"example.com/app/config"
	"example.com/app/decoy"
	"example.com/app/rest"
	"example.com/app/store"
	"k8s.io/utils/clock"
)

// Ctx is context.Context under another name.
type Ctx = context.Context

// Local is the type of a test table's field below.
type Local struct{}

func (l *Local) Put(k string) {}

func update(client rest.Interface) {
	client.Patch("json")
}

func pair(a, b rest.Interface) {
	a.Get()
	b.Patch("merge")
}

func multiLine(
	ctx context.Context,
	s *store.Store,
) {
	s.Put("multi")
}

func open() (s *store.Store) {
	s.Put("result")
	return s
}

func block() {
	var (
		s   *store.Store
		err error
	)
	s.Put("block")
	_ = err
}

func closure() {
	put := func(s *store.Store) {
		s.Put("closure")
	}
	_ = put
}

func table(s *store.Store) {
	cases := []struct {
		s *Local
	}{}
	_ = cases
	s.Put("table")
}

func flushAll(c *store.Cached) {
	c.Put("embedded")
}

func viaAlias(a api.Alias) {
	a.Get("alias")
}

func value(s *store.Store) {
	put := s.Put
	_ = put
}

func chain(cfg *config.Config) {
	cfg.Store.Put("chain")
}

func shadow(s *store.Store) {
	if s != nil {
		s := decoy.New()
		s.Put("shadow")
	}
}

func serve(w http.ResponseWriter, writer http.ResponseWriter, req *http.Request) {
	w.Header()
	writer.Header()
	req.WithContext(context.Background())
	req.URL.Query()
}

func tick(c clock.PassiveClock) {
	c.Now()
}

func wait(ctx context.Context, c Ctx) {
	ctx.Done()
	c.Done()
}

func send() {
	var rw http.ResponseWriter
	rw.Write(nil)
	cl := &http.Client{}
	cl.Do(nil)
}

func now(realClock clock.PassiveClock) {
	tick := realClock.Now
	_ = tick
}
"#,
    ),
];

/// Upstream "a Go receiver declared through a package" and "a Go receiver of
/// a type from outside the project".
#[test]
fn pr2706_a_go_receiver_declared_through_a_package() {
    let project = index(DECLARED);
    let graph = project.graph();
    let at = |snippet: &str| {
        reached_at(graph, DECLARED, "handlers/handlers.go", snippet, |e, t| {
            format!("{} ({})", t.qualified_name, metadata_of(e))
        })
    };
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let mut c = Checks::default();
    for (snippet, want) in [
        (
            "client.Patch(\"json\")",
            "Interface::Patch (instance-method 0.9)",
        ),
        ("a.Get()", "Interface::Get (instance-method 0.9)"),
        (
            "b.Patch(\"merge\")",
            "Interface::Patch (instance-method 0.9)",
        ),
        ("s.Put(\"multi\")", "Store::Put (instance-method 0.9)"),
        ("s.Put(\"result\")", "Store::Put (instance-method 0.9)"),
        ("s.Put(\"block\")", "Store::Put (instance-method 0.9)"),
        ("s.Put(\"closure\")", "Store::Put (instance-method 0.9)"),
        ("s.Put(\"table\")", "Store::Put (instance-method 0.9)"),
        ("c.Put(\"embedded\")", "Store::Put (instance-method 0.9)"),
        ("a.Get(\"alias\")", "Store::Get (instance-method 0.9)"),
        ("put := s.Put", "Store::Put (function-ref 0.9)"),
        (
            "cfg.Store.Put(\"chain\")",
            "Store::Put (instance-method 0.85)",
        ),
    ] {
        c.eq(snippet, at(snippet), s(&[want]));
    }
    c.eq(
        "shadow",
        at("s.Put(\"shadow\")")
            .into_iter()
            .filter(|r| r.starts_with("Store::"))
            .collect::<Vec<_>>(),
        vec![],
    );
    for snippet in [
        "w.Header()",
        "writer.Header()",
        "req.WithContext(",
        "req.URL.Query()",
        "c.Now()",
        "ctx.Done()",
        "c.Done()",
        "rw.Write(nil)",
        "cl.Do(nil)",
        "tick := realClock.Now",
    ] {
        c.eq(snippet, at(snippet), vec![]);
    }
    c.done(graph);
}

// ----- go-local-shadows-function (#2597) ------------------------------------

const RUN: &str = "func run(a, b int) int { return a + b }";

/// `calls <name> L<line>` of every `calls` edge from the function `from` to
/// a function, the project `package main` with the package-level `run`,
/// `body`, and a `main` calling `call` (upstream `edges` of `mainGo`).
fn main_go_calls(files: &[(&str, &str)], from: &str) -> Vec<String> {
    let project = index(files);
    let graph = project.graph();
    let from = graph
        .nodes
        .iter()
        .find(|n| n.kind == "function" && n.name == from)
        .unwrap_or_else(|| panic!("{from}\n{}", graph.report()));
    graph
        .edges
        .iter()
        .filter(|e| e.source == from.id && e.kind == "calls")
        .filter_map(|e| Some((e, graph.node(&e.target)?)))
        .filter(|(_, t)| t.kind == "function")
        .map(|(e, t)| format!("calls {} L{}", t.name, e.line.unwrap_or(0)))
        .collect()
}

fn main_go(body: &str, call: &str) -> String {
    format!("package main\n\n{RUN}\n\n{body}\n\nfunc main() {{ {call} }}\n")
}

/// Upstream's "keeps the edge for …" cases (#2597): a body declaring `run`
/// somewhere, and the line of the call to the package function it keeps.
const KEPT_EDGES: [(&str, &str, &str); 8] = [
    (
        "a call before the local is declared",
        "func use() {\n\trun(1, 2)\n\trun := func() {}\n\trun()\n}",
        "calls run L6",
    ),
    (
        "a local initialised from the package function",
        "func use() {\n\trun := run(1, 2)\n\t_ = run\n}",
        "calls run L6",
    ),
    (
        "a call after the block declaring the local",
        "func use() {\n\tif true {\n\t\trun := func() {}\n\t\trun()\n\t}\n\trun(1, 2)\n}",
        "calls run L10",
    ),
    (
        "a sibling case clause",
        "func use(x int) int {\n\tswitch x {\n\tcase 1:\n\t\trun := func(a, b int) int { return a }\n\t\treturn run(1, 2)\n\tcase 2:\n\t\treturn run(1, 2)\n\t}\n\treturn 0\n}",
        "calls run L11",
    ),
    (
        "a select default after a case declaring the local",
        "func use(ch chan int) int {\n\tselect {\n\tcase <-ch:\n\t\trun := func(a, b int) int { return a }\n\t\treturn run(1, 2)\n\tdefault:\n\t\treturn run(1, 2)\n\t}\n}",
        "calls run L11",
    ),
    (
        "a pointer-to-func result naming a parameter run",
        "func use() *func(run int) int {\n\t_ = run(1, 2)\n\treturn nil\n}",
        "calls run L6",
    ),
    (
        "a send-only channel-of-func result naming a parameter run",
        "func use() chan<- func(run int) {\n\t_ = run(1, 2)\n\treturn nil\n}",
        "calls run L6",
    ),
    (
        "a func-type result naming a parameter run",
        "func use() func(run int) int {\n\t_ = run(1, 2)\n\treturn nil\n}",
        "calls run L6",
    ),
];

/// Upstream "keeps the edge for …", the half that is #2597's: a later call to
/// the package function is not shadowed by a name a sibling case clause, an
/// ended block or a func-typed result's parameter list declares, nor by a
/// local declared after it or initialised from it. The scope reader decides
/// those (`go_scope.rs`'s unit test); the gate that drops a call to the
/// local itself is #2658's.
#[test]
fn pr2597_a_go_name_a_clause_or_func_result_declares_shadows_no_later_call() {
    let mut failed = Vec::new();
    for (label, body, want) in KEPT_EDGES {
        let source = main_go(body, "use()");
        let got = main_go_calls(
            &[
                ("go.mod", "module example.com/app\n\ngo 1.22\n"),
                ("main.go", &source),
            ],
            "use",
        );
        if !got.iter().any(|edge| edge == want) {
            failed.push(format!("{label}: got {got:?}, want {want:?} among them"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// The same, whole: the call to the local itself links nothing (#2658's
/// gate).
#[test]
#[ignore = "B-GO4: the shadowed function value gate (#2658) lands with B-GO4"]
fn pr2597_a_go_name_a_clause_or_func_result_declares_keeps_only_the_later_call() {
    let mut failed = Vec::new();
    for (label, body, want) in KEPT_EDGES {
        let source = main_go(body, "use()");
        let got = main_go_calls(
            &[
                ("go.mod", "module example.com/app\n\ngo 1.22\n"),
                ("main.go", &source),
            ],
            "use",
        );
        if got != [want] {
            failed.push(format!("{label}: got {got:?}, want [{want:?}]"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Upstream "a Go local or parameter shadows a same-named package function"
/// (#2580): a call to the local is no call of the package function. The
/// gate is upstream's #2658, a row of its own.
#[test]
#[ignore = "B-GO4: the shadowed function value gate (#2658) lands with B-GO4"]
fn pr2597_a_go_local_or_parameter_shadows_a_same_named_package_function() {
    let cases = [
        (
            "a := closure",
            "func use() string {\n\trun := func(s string) string { return s }\n\treturn run(\"x\")\n}",
            "use()",
        ),
        (
            "a func parameter",
            "func use(run func(string) string) string {\n\treturn run(\"x\")\n}",
            "use(nil)",
        ),
        (
            "a var closure",
            "func use() string {\n\tvar run = func(s string) string { return s }\n\treturn run(\"x\")\n}",
            "use()",
        ),
        (
            "an if-header local",
            "func use() string {\n\tif run := func(s string) string { return s }; true {\n\t\treturn run(\"x\")\n\t}\n\treturn \"\"\n}",
            "use()",
        ),
        (
            "a named result",
            "func use() (run func(string) string) {\n\trun = func(s string) string { return s }\n\trun(\"x\")\n\treturn\n}",
            "use()",
        ),
        (
            "a range value",
            "func use(fns []func()) {\n\tfor _, run := range fns {\n\t\trun()\n\t}\n}",
            "use(nil)",
        ),
    ];
    let mut failed = Vec::new();
    for (label, body, call) in cases {
        let source = main_go(body, call);
        let got = main_go_calls(
            &[
                ("go.mod", "module example.com/app\n\ngo 1.22\n"),
                ("main.go", &source),
            ],
            "use",
        );
        if got.iter().any(|e| e.contains(" run ")) {
            failed.push(format!("{label}: {got:?}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
